const std = @import("std");
const engine_mod = @import("engine.zig");
const core = @import("../core/core.zig");
const kiln = @import("kiln");
const gl = kiln.gfx.gl.c;
const kiln_png = kiln.headless.png;
const hashF = @import("../render/textures.zig").hashF;

pub const SIM_W: i32 = 1920;
pub const SIM_H: i32 = 1080;

pub const EglHeadless = kiln.headless.egl.EglHeadless;

/// Hand-declared bindings for Kiln's bundled `deps/stb_truetype_impl.c` (host-only simulator
/// Clearlogos), mirroring `kiln/tools/bake_atlas.zig`; layout is checked against stb's ABI below.
const stbtt = struct {
    pub const stbtt__buf = extern struct {
        data: ?[*]u8,
        cursor: c_int,
        size: c_int,
    };

    pub const stbtt_fontinfo = extern struct {
        userdata: ?*anyopaque,
        data: ?[*]u8,
        fontstart: c_int,
        numGlyphs: c_int,
        loca: c_int,
        head: c_int,
        glyf: c_int,
        hhea: c_int,
        hmtx: c_int,
        vhea: c_int,
        vmtx: c_int,
        kern: c_int,
        gpos: c_int,
        svg: c_int,
        index_map: c_int,
        indexToLocFormat: c_int,
        cff: stbtt__buf,
        charstrings: stbtt__buf,
        gsubrs: stbtt__buf,
        subrs: stbtt__buf,
        fontdicts: stbtt__buf,
        fdselect: stbtt__buf,
    };

    pub extern fn stbtt_InitFont(info: *stbtt_fontinfo, data: [*]const u8, offset: c_int) callconv(.c) c_int;
    pub extern fn stbtt_ScaleForPixelHeight(info: *const stbtt_fontinfo, pixels: f32) callconv(.c) f32;
    pub extern fn stbtt_GetFontVMetrics(info: *const stbtt_fontinfo, ascent: ?*c_int, descent: ?*c_int, lineGap: ?*c_int) callconv(.c) void;
    pub extern fn stbtt_GetCodepointHMetrics(info: *const stbtt_fontinfo, codepoint: c_int, advanceWidth: ?*c_int, leftSideBearing: ?*c_int) callconv(.c) void;
    pub extern fn stbtt_GetCodepointBitmapBox(font: *const stbtt_fontinfo, codepoint: c_int, scale_x: f32, scale_y: f32, ix0: ?*c_int, iy0: ?*c_int, ix1: ?*c_int, iy1: ?*c_int) callconv(.c) void;
    pub extern fn stbtt_MakeCodepointBitmap(info: *const stbtt_fontinfo, output: [*]u8, out_w: c_int, out_h: c_int, out_stride: c_int, scale_x: f32, scale_y: f32, codepoint: c_int) callconv(.c) void;
};

comptime {
    const P = @sizeOf(?*anyopaque);
    if (@sizeOf(stbtt.stbtt__buf) != P + 8 or @offsetOf(stbtt.stbtt__buf, "cursor") != P) @compileError("stbtt__buf ABI mismatch");
    if (@sizeOf(stbtt.stbtt_fontinfo) != 8 * P + 104 or @offsetOf(stbtt.stbtt_fontinfo, "head") != 2 * P + 12 or
        @offsetOf(stbtt.stbtt_fontinfo, "cff") != 2 * P + 56 or @offsetOf(stbtt.stbtt_fontinfo, "fdselect") != 7 * P + 96)
    {
        @compileError("stbtt_fontinfo ABI mismatch");
    }
}

const FONT_BOLD_BYTES = @embedFile("font_bold");

// -----------------------------------------------------------------------------
// v2 fixtures
// -----------------------------------------------------------------------------
const SIM_HOME_JSON =
    \\{
    \\  "generated_at": "2026-11-28T02:27:00Z",
    \\  "brain_name": "Velvet Brain",
    \\  "rails": [
    \\    { "id": "continue-movies", "section": "movies", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "movie:9001", "ids": { "tmdb": 9001 }, "kind": "movie", "title": "Constantine", "year": 2005,
    \\        "overview": "An occult detective and a policewoman uncover a war between angels and demons beneath Los Angeles.",
    \\        "rating": 7.6, "runtime_mins": 121, "certification": "R", "genres": ["Fantasy", "Action", "Horror"], "director": "Francis Lawrence",
    \\        "backdrop_path": "/sim/backdrop/constantine", "landscape_path": "/sim/backdrop/constantine", "clearlogo_path": "/sim/logo/constantine",
    \\        "trailer_youtube_key": "abc",
    \\        "palette": { "focus_rgb": [226, 128, 58], "ambient_rgb": [52, 22, 10], "on_focus_rgb": [12, 10, 16] },
    \\        "progress": { "position_secs": 1846, "duration_secs": 7260, "percent": 25.4, "watched": false } },
    \\      { "id": "movie:9002", "ids": { "tmdb": 9002 }, "kind": "movie", "title": "The Sea Beast", "year": 2022,
    \\        "overview": "A young stowaway and a legendary hunter chart a course into uncharted waters.",
    \\        "runtime_mins": 115, "certification": "PG", "genres": ["Animation", "Adventure"],
    \\        "landscape_path": "/sim/backdrop/seabeast",
    \\        "palette": { "focus_rgb": [72, 168, 204], "ambient_rgb": [12, 32, 42], "on_focus_rgb": [8, 12, 16] },
    \\        "progress": { "position_secs": 4500, "duration_secs": 6900, "percent": 65.2, "watched": false } },
    \\      { "id": "movie:9003", "ids": { "tmdb": 9003 }, "kind": "movie", "title": "Salt Road", "year": 2026,
    \\        "overview": "Two sisters drive a failing truck across the salt flats to deliver one last cargo.",
    \\        "runtime_mins": 104, "certification": "PG-13", "genres": ["Drama"],
    \\        "landscape_path": "/sim/backdrop/saltroad",
    \\        "palette": { "focus_rgb": [214, 196, 160], "ambient_rgb": [40, 34, 26], "on_focus_rgb": [8, 12, 16] },
    \\        "progress": { "position_secs": 900, "duration_secs": 6240, "percent": 14.0, "watched": false } },
    \\      { "id": "movie:9004", "ids": { "tmdb": 9004 }, "kind": "movie", "title": "Winter Atlas", "year": 2025,
    \\        "overview": "A cartographer maps a frozen archipelago that keeps rearranging itself.",
    \\        "runtime_mins": 132, "certification": "PG-13", "genres": ["Mystery"],
    \\        "palette": { "focus_rgb": [150, 170, 196], "ambient_rgb": [18, 24, 34], "on_focus_rgb": [8, 12, 16] },
    \\        "progress": { "position_secs": 5000, "duration_secs": 7900, "percent": 63.0, "watched": false } }
    \\    ]},
    \\    { "id": "continue-tv", "section": "tv", "title": "Continue Watching", "card_style": "landscape", "items": [
    \\      { "id": "series:77001", "ids": { "tmdb": 77001 }, "kind": "series", "title": "The Glass Coast", "year": 2024,
    \\        "overview": "A lighthouse keeper's daughter returns to a coastal town where the tide hides a decades-old secret.",
    \\        "rating": 8.5, "certification": "TV-MA", "genres": ["Mystery", "Drama"], "clearlogo_path": "/sim/logo/glasscoast",
    \\        "backdrop_path": "/sim/backdrop/glasscoast", "landscape_path": "/sim/backdrop/glasscoast",
    \\        "palette": { "focus_rgb": [96, 150, 168], "ambient_rgb": [14, 26, 30], "on_focus_rgb": [8, 12, 16] },
    \\        "progress": { "season": 1, "episode": 6, "position_secs": 1200, "duration_secs": 2880, "percent": 41.0, "watched": false } }
    \\    ]},
    \\    { "id": "continue-anime", "section": "anime", "title": "Continue Watching", "card_style": "landscape", "items": [] }
    \\  ]
    \\}
;

const FeedSpec = struct { title: []const u8, year: u16, cert: []const u8, mins: u16, rgb: [3]u8, amb: [3]u8 };

const MOVIE_FEED = [_]FeedSpec{
    .{ .title = "The Odyssey", .year = 2026, .cert = "R", .mins = 173, .rgb = .{ 224, 120, 52 }, .amb = .{ 56, 22, 10 } },
    .{ .title = "Glass Harbor", .year = 2026, .cert = "PG-13", .mins = 118, .rgb = .{ 92, 140, 168 }, .amb = .{ 14, 24, 32 } },
    .{ .title = "Midnight Cartographer", .year = 2025, .cert = "PG-13", .mins = 126, .rgb = .{ 120, 104, 168 }, .amb = .{ 22, 18, 36 } },
    .{ .title = "The Last Lighthouse", .year = 2026, .cert = "PG", .mins = 101, .rgb = .{ 206, 170, 96 }, .amb = .{ 38, 30, 14 } },
    .{ .title = "Ember & Ash", .year = 2026, .cert = "R", .mins = 134, .rgb = .{ 196, 72, 48 }, .amb = .{ 44, 14, 10 } },
    .{ .title = "Paper Moons", .year = 2024, .cert = "PG-13", .mins = 109, .rgb = .{ 212, 196, 170 }, .amb = .{ 36, 32, 26 } },
    .{ .title = "The Quiet Engine", .year = 2026, .cert = "R", .mins = 141, .rgb = .{ 120, 150, 120 }, .amb = .{ 18, 26, 18 } },
    .{ .title = "Northern Verse", .year = 2025, .cert = "PG-13", .mins = 117, .rgb = .{ 110, 160, 190 }, .amb = .{ 12, 22, 32 } },
    .{ .title = "Copper Sky", .year = 2026, .cert = "PG-13", .mins = 122, .rgb = .{ 200, 120, 70 }, .amb = .{ 40, 20, 12 } },
    .{ .title = "Hollow Bell", .year = 2026, .cert = "R", .mins = 98, .rgb = .{ 150, 140, 120 }, .amb = .{ 26, 24, 20 } },
    .{ .title = "Low Tide Hotel", .year = 2025, .cert = "R", .mins = 112, .rgb = .{ 90, 150, 150 }, .amb = .{ 12, 28, 28 } },
    .{ .title = "The Orchard Line", .year = 2026, .cert = "PG", .mins = 104, .rgb = .{ 170, 180, 100 }, .amb = .{ 26, 30, 14 } },
    .{ .title = "Signal Fire", .year = 2026, .cert = "PG-13", .mins = 128, .rgb = .{ 220, 110, 60 }, .amb = .{ 46, 18, 10 } },
    .{ .title = "Small Hours", .year = 2024, .cert = "R", .mins = 95, .rgb = .{ 130, 120, 160 }, .amb = .{ 20, 18, 30 } },
    .{ .title = "Marigold", .year = 2026, .cert = "PG", .mins = 99, .rgb = .{ 226, 170, 70 }, .amb = .{ 40, 28, 10 } },
    .{ .title = "Iron Garden", .year = 2025, .cert = "PG-13", .mins = 137, .rgb = .{ 140, 150, 150 }, .amb = .{ 22, 24, 26 } },
    .{ .title = "Afterglow", .year = 2026, .cert = "PG-13", .mins = 111, .rgb = .{ 210, 140, 120 }, .amb = .{ 40, 22, 20 } },
    .{ .title = "The Ninth Wave", .year = 2026, .cert = "PG-13", .mins = 146, .rgb = .{ 80, 120, 170 }, .amb = .{ 10, 18, 34 } },
};

const SIM_DISCOVERY_JSON =
    \\{"categories":[
    \\ {"id":"genre:movie:53","label":"Thriller","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:27","label":"Horror","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:878","label":"Sci-Fi","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:28","label":"Action","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:35","label":"Comedy","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:18","label":"Drama","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:9648","label":"Mystery","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:80","label":"Crime","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:14","label":"Fantasy","group":"genre","section":"movies"},
    \\ {"id":"genre:movie:16","label":"Animation","group":"genre","section":"movies"},
    \\ {"id":"boxoffice_movies","label":"Box Office Top 10","group":"list","section":"movies"},
    \\ {"id":"blockbusters","label":"All-Time Blockbusters","group":"list","section":"movies"},
    \\ {"id":"top_rated_movies","label":"Top Rated Classics","group":"list","section":"movies"},
    \\ {"id":"now_playing_movies","label":"In Theaters Now","group":"list","section":"movies"},
    \\ {"id":"studio:movie:41077","label":"A24","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:127929|43","label":"Searchlight","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:10146","label":"Focus Features","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:90733","label":"NEON","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:3172","label":"Blumhouse","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:3","label":"Pixar","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:10342","label":"Studio Ghibli","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:11537","label":"Laika","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:521","label":"DreamWorks","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:2|6125","label":"Disney","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:174","label":"Warner Bros.","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:33","label":"Universal","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:4","label":"Paramount","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:5|34","label":"Sony Pictures","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:420","label":"Marvel Studios","group":"studio","section":"movies"},
    \\ {"id":"studio:movie:1","label":"Lucasfilm","group":"studio","section":"movies"},
    \\ {"id":"network:tv:49|3186","label":"HBO","group":"network","section":"tv"},
    \\ {"id":"network:tv:2552","label":"Apple TV","group":"network","section":"tv"},
    \\ {"id":"network:tv:88|1035","label":"FX","group":"network","section":"tv"},
    \\ {"id":"network:tv:174|4661","label":"AMC","group":"network","section":"tv"},
    \\ {"id":"network:tv:4|332|3|100","label":"BBC","group":"network","section":"tv"},
    \\ {"id":"network:tv:213","label":"Netflix","group":"network","section":"tv"},
    \\ {"id":"network:tv:453","label":"Hulu","group":"network","section":"tv"},
    \\ {"id":"network:tv:1024","label":"Prime Video","group":"network","section":"tv"},
    \\ {"id":"network:tv:2739","label":"Disney+","group":"network","section":"tv"},
    \\ {"id":"network:tv:67","label":"Showtime","group":"network","section":"tv"},
    \\ {"id":"network:tv:318","label":"Starz","group":"network","section":"tv"},
    \\ {"id":"network:tv:4330","label":"Paramount+","group":"network","section":"tv"},
    \\ {"id":"network:tv:80","label":"Adult Swim","group":"network","section":"tv"}
    \\]}
;

const SIM_SERIES_JSON =
    \\{"item":{"id":"series:77001","ids":{"tmdb":77001},"kind":"series","title":"The Glass Coast","year":2024,"certification":"TV-MA","rating":8.5,
    \\  "overview":"A lighthouse keeper's daughter returns to the coastal town she fled, where every low tide uncovers another piece of the night her mother vanished.",
    \\  "clearlogo_path":"/sim/logo/glasscoast","backdrop_path":"/sim/backdrop/glasscoast",
    \\  "palette":{"focus_rgb":[96,150,168],"ambient_rgb":[14,26,30],"on_focus_rgb":[8,12,16]}},
    \\ "seasons":[
    \\  {"season_number":1,"name":"Season 1","overview":"","air_date":"2024-03-01","episode_count":8,"poster_path":null,"watched_count":5,"in_progress_episode":6},
    \\  {"season_number":2,"name":"Season 2","overview":"","air_date":"2026-03-01","episode_count":6,"poster_path":null,"watched_count":0,"in_progress_episode":null}
    \\ ],
    \\ "active_season":1,
    \\ "episodes":[
    \\  {"season":1,"episode":1,"title":"Slack Water","rating":8.1,"overview":"Mara returns home for a funeral and finds the lighthouse lamp burning.","runtime_mins":52,"still_path":"/sim/still/1","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":2,"title":"The Keeper's Log","overview":"An old logbook names a boat that never existed.","runtime_mins":48,"still_path":"/sim/still/2","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":3,"title":"Spring Tide","overview":"The harbor floods and a sealed room opens.","runtime_mins":47,"still_path":"/sim/still/3","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":4,"title":"Foghorn","overview":"Someone is signalling from the reef at night.","runtime_mins":50,"still_path":"/sim/still/4","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":5,"title":"Undertow","rating":8.7,"overview":"Mara confronts the harbormaster about the night of the storm.","runtime_mins":49,"still_path":"/sim/still/5","progress":{"percent":100.0,"watched":true}},
    \\  {"season":1,"episode":6,"title":"What the Water Keeps","rating":9.2,"overview":"A diver brings up a locked tin box from the wreck, and the town's careful silence finally starts to crack under the weight of what is inside.","runtime_mins":51,"still_path":"/sim/still/6","progress":{"percent":41.0,"watched":false}},
    \\  {"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","runtime_mins":53,"still_path":"/sim/still/7","progress":null},
    \\  {"season":1,"episode":8,"title":"High Water Mark","overview":"The tide turns.","runtime_mins":58,"still_path":"/sim/still/8","progress":null}
    \\ ],
    \\ "next_up":{"season":1,"episode":6,"title":"What the Water Keeps","resume_secs":1250.0,"is_resume":true}}
;

const SIM_SEARCH_HOME_JSON =
    \\{"brain_name":"Velvet Brain","rails":[{"id":"search","section":"search","title":"Search: sa","card_style":"poster","items":[
    \\ {"id":"movie:9003","kind":"movie","title":"Salt Road","year":2026,"palette":{"focus_rgb":[214,196,160],"ambient_rgb":[40,34,26]}},
    \\ {"id":"movie:501","kind":"movie","title":"Saffron Dunes","year":2025,"palette":{"focus_rgb":[220,150,70],"ambient_rgb":[44,26,10]}},
    \\ {"id":"series:502","kind":"series","title":"Salt & Silver","year":2023,"palette":{"focus_rgb":[150,170,180],"ambient_rgb":[20,26,30]}},
    \\ {"id":"movie:503","kind":"movie","title":"Sanctuary Line","year":2026,"palette":{"focus_rgb":[120,140,110],"ambient_rgb":[18,24,16]}},
    \\ {"id":"anime:504","kind":"anime","title":"Sakura Signal","year":2024,"palette":{"focus_rgb":[210,140,160],"ambient_rgb":[40,20,26]}},
    \\ {"id":"movie:505","kind":"movie","title":"Sand Castles","year":2022,"palette":{"focus_rgb":[200,170,120],"ambient_rgb":[36,30,20]}},
    \\ {"id":"series:506","kind":"series","title":"Saturn Station","year":2026,"palette":{"focus_rgb":[110,120,170],"ambient_rgb":[16,18,32]}},
    \\ {"id":"movie:507","kind":"movie","title":"Savage Garden","year":2025,"palette":{"focus_rgb":[150,170,90],"ambient_rgb":[24,30,12]}}
    \\]}]}
;
const SIM_STREAMS_JSON =
    \\{
    \\  "elapsed_ms": 284,
    \\  "candidates": [
    \\    {
    \\      "id": "st-1",
    \\      "provider": "torrentio",
    \\      "debrid_provider": "RD",
    \\      "raw_title": "You.Can.See.Everything.2026.2160p.WEB-DL.DV.HDR10.HEVC.AC3.5.1-VELVET.mkv",
    \\      "direct_url": "velvet-stream:st-1",
    \\      "size_bytes": 24800000000,
    \\      "seeders": 412,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "audio": "AC3", "channels": "5.1", "is_remux": false, "is_webdl": true, "is_cam": false },
    \\      "score": 985,
    \\      "optical_badge": "optical_native"
    \\    },
    \\    {
    \\      "id": "st-2",
    \\      "provider": "comet",
    \\      "debrid_provider": "PM",
    \\      "raw_title": "You.Can.See.Everything.2026.2160p.UHD.BluRay.HDR10.AV1.DTS.5.1-NOIR.mkv",
    \\      "direct_url": "velvet-stream:st-2",
    \\      "size_bytes": 19400000000,
    \\      "seeders": 268,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "AV1", "hdr": "HDR10", "audio": "DTS", "channels": "5.1", "is_remux": false, "is_webdl": false, "is_cam": false },
    \\      "score": 952,
    \\      "optical_badge": "optical_native"
    \\    },
    \\    {
    \\      "id": "st-3",
    \\      "provider": "torrentio",
    \\      "debrid_provider": "RD",
    \\      "raw_title": "You.Can.See.Everything.2026.2160p.WEB-DL.DV.HEVC.DDP.5.1.Atmos-FLUX.mkv",
    \\      "direct_url": "velvet-stream:st-3",
    \\      "size_bytes": 21200000000,
    \\      "seeders": 324,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "audio": "EAC3", "channels": "5.1", "is_remux": false, "is_webdl": true, "is_cam": false },
    \\      "score": 874,
    \\      "optical_badge": "optical_downmix"
    \\    },
    \\    {
    \\      "id": "st-4",
    \\      "provider": "torz",
    \\      "debrid_provider": "RD",
    \\      "raw_title": "You.Can.See.Everything.2026.2160p.UHD.REMUX.DV.HDR10.HEVC.TrueHD.7.1.mkv",
    \\      "direct_url": "velvet-stream:st-4",
    \\      "size_bytes": 68400000000,
    \\      "seeders": 118,
    \\      "cached": true,
    \\      "parsed": { "resolution": 2160, "codec": "HEVC", "hdr": "DV", "audio": "TRUEHD", "channels": "7.1", "is_remux": true, "is_webdl": false, "is_cam": false },
    \\      "score": 740,
    \\      "optical_badge": "optical_heavy"
    \\    },
    \\    {
    \\      "id": "st-5",
    \\      "provider": "comet",
    \\      "debrid_provider": "PM",
    \\      "raw_title": "You.Can.See.Everything.2026.1080p.BluRay.HEVC.AC3.5.1-SPARKS.mkv",
    \\      "direct_url": "velvet-stream:st-5",
    \\      "size_bytes": 8900000000,
    \\      "seeders": 186,
    \\      "cached": true,
    \\      "parsed": { "resolution": 1080, "codec": "HEVC", "hdr": "SDR", "audio": "AC3", "channels": "5.1", "is_remux": false, "is_webdl": false, "is_cam": false },
    \\      "score": 690,
    \\      "optical_badge": "optical_native"
    \\    }
    \\  ]
    \\}
;

/// Phone-pairing payload used by the batch capture and by `velvet-sim --mcp` fixtures.
/// Values are secrets: semantic nodes mark them `.secret`, and exported PNGs mask the pixels.
pub const SIM_PAIRING_JSON =
    \\{"brain_name":"Velvet Home Theater","lan_url":"http://192.168.1.50:7420","tailscale_url":"http://velvet-brain.tailnet-9c2a.ts.net:7420","pair_code":"482913","remote_url":"http://192.168.1.50:7420/remote"}
;

pub const SIM_SETTINGS_JSON =
    \\{"audio_output":"auto","resolved_audio_output":"optical_spdif","volume_leveling":false,"audio_lang":"original","nav_sound":"velvet_felt","seek_step_secs":15,"instant_trailer":false,"auto_play_next":true,"reduced_motion":false,"sub_default":"on","sub_lang":"en","sub_style":"minimal","sub_color":"white","sub_opacity":"default","sub_size":"default","sub_position":"default","sub_stream_styling":"velvet","sub_speaker_sfx":true,"translate_foreign":true,"brain_url":"http://192.168.1.50:7420","brain_source":"discovered","brain_reachable":true,"brain_socket_open":true,"device_name":"Living Room Fire TV","device_model":"AFTDCT31","device_id":"aftdct31-9f2a1c44","max_resolution":"4K","max_bitrate_mbps":65,"codecs":"HEVC · AV1 · DV · HDR10","app_version":"0.1.0"}
;

pub const SimFixture = enum {
    home,
    search,
    series,
    streams,
    pairing,
    playback,
    connection_wall,
    settings,
    profiles,
    radar,
};

const SIM_PROFILES =
    \\{"action":"profiles","ok":true,"active_id":"household","profiles":[
    \\  {"id":"household","name":"Everyone","color":"oxblood"},
    \\  {"id":"profile:alex","name":"Alex","color":"bottle"},
    \\  {"id":"profile:sam","name":"Sam","color":"ochre"},
    \\  {"id":"guest","name":"Guest night","color":"teal"}]}
;

pub const SimClock = struct {
    hour: u8 = 20,
    minute: u8 = 42,
};

/// Loads one synthetic batch-capture fixture onto a fresh-or-live `AppState`.
/// Caller resets `app` first when fixtures must not stack. Motion is reduced so overlays snap.
pub fn applySimFixture(app: *core.AppState, fixture: SimFixture, clock: SimClock) !void {
    app.setReducedMotion(true);
    app.clock.setFixed(clock.hour, clock.minute);
    switch (fixture) {
        .home => {
            try app.setHomeJson(SIM_HOME_JSON);
            try app.setDiscoveryJson(SIM_DISCOVERY_JSON);
            app.ensureValidBrowseFocus();
        },
        .profiles => {
            try app.setHistoryActionJson(SIM_PROFILES);
            try app.setHomeJson(SIM_HOME_JSON);
            app.openDrawer();
            app.drawer_idx = app.drawerSections().len;
            app.onDpad(.select);
            app.onDpad(.down);
        },
        .search => {
            try app.setHomeJson(SIM_SEARCH_HOME_JSON);
            if (app.section != .search) {
                app.section = .search;
                app.focus_zone = .search_keyboard;
            }
            app.ensureValidBrowseFocus();
        },
        .series, .radar => {
            try app.setHomeJson(SIM_HOME_JSON);
            app.section = .tv_shows;
            app.tab = .continue_watching;
            app.focus_zone = .content_grid;
            app.focused_item_idx = 0;
            const item = app.focusedItem() orelse return error.FixtureNotReady;
            app.openSeries(item, .browse);
            try app.setSeriesJson(SIM_SERIES_JSON);
            app.series.loading = false;
            app.series.load_failed = false;
            if (fixture == .radar) {
                try app.setHistoryActionJson(SIM_PROFILES);
                try app.setHistoryActionJson(
                    \\{"action":"radar","ok":true,"media_id":"series:77001","mode":"season","items":[
                    \\{"media_id":"series:77001","mode":"season","season":1,"summary":"Season 1 · 8 of 8 episodes found · English dub unconfirmed"}]}
                );
                app.series_ep_focus = .radar;
                app.onDpad(.select);
            }
        },
        .streams => {
            try app.setHomeJson(SIM_HOME_JSON);
            const item = app.focusedItem() orelse return error.FixtureNotReady;
            app.openDetail(item);
            try app.setStreamsJson(SIM_STREAMS_JSON);
            if (!app.source_picker.open) return error.FixtureNotReady;
        },
        .pairing => {
            try app.setHomeJson(SIM_HOME_JSON);
            try app.setDiscoveryJson(SIM_DISCOVERY_JSON);
            app.openPairingModal();
            try app.setPairingJson(SIM_PAIRING_JSON);
        },
        .playback => {
            try app.setHomeJson(SIM_HOME_JSON);
            try app.setHistoryActionJson(SIM_PROFILES);
            app.setPlaybackState(true, false, 1846, 7260, "Constantine", "4K");
        },
        .connection_wall => {
            try app.setHomeJson(SIM_HOME_JSON);
            const item = app.focusedItem() orelse return error.FixtureNotReady;
            app.openDetail(item);
            const conns =
                \\{"media_id":"movie:9001","connections":[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Francis Lawrence","titles":4}]}
            ;
            try app.setConnectionsJson(conns);
            if (app.detail_conn_count == 0) return error.FixtureNotReady;
            app.focus_zone = .detail_connections;
            app.onDpadRepeat(.select, false);
            if (app.screen_mode != .connection_wall) return error.FixtureNotReady;
            const wall =
                \\{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Francis Lawrence","total":1,"watched":0,"enriched":true,"items":[{"id":"movie:9001","kind":"movie","title":"Constantine","year":2005,"runtime_mins":121,"overview":"","genres":["Fantasy"],"poster_path":"/sim/poster/constantine","poster_has_title":false,"backdrop_path":"/sim/backdrop/constantine","palette":{"focus_rgb":[226,128,58],"ambient_rgb":[52,22,10],"on_focus_rgb":[8,12,16]}}]}
            ;
            try app.setConnectionWallJson(wall);
        },
        .settings => {
            app.section = .settings;
            app.screen_mode = .browse;
            app.focus_zone = .content_grid;
            try app.setSettingsJson(SIM_SETTINGS_JSON);
            app.ensureValidBrowseFocus();
        },
    }
}

fn resolveMediaDir(allocator: std.mem.Allocator) ![]u8 {
    // Support invoking from either repo root or client-tv/engine
    if (std.Io.Dir.cwd().access(io, "client-tv/engine", .{})) |_| {
        return allocator.dupe(u8, "client-tv/engine/zig-out/sim-captures");
    } else |_| {}
    return allocator.dupe(u8, "zig-out/sim-captures");
}

fn buildMovieFeedJson(allocator: std.mem.Allocator, feed: []const u8, title: []const u8, first: usize, n: usize) ![]u8 {
    return buildShelfFeedJson(allocator, feed, title, "movies", "movie", first, n);
}

/// A poster-wall feed page for any shelf (`kind` "movie" or "series"), painted from `MOVIE_FEED`.
fn buildShelfFeedJson(allocator: std.mem.Allocator, feed: []const u8, title: []const u8, section: []const u8, kind: []const u8, first: usize, n: usize) ![]u8 {
    var list: std.Io.Writer.Allocating = .init(allocator);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"{s}\",\"section\":\"{s}\",\"page\":1,\"has_more\":{s},\"items\":[", .{ feed, title, section, if (n > 0) "true" else "false" });
    for (0..n) |k| {
        const i = (first + k) % MOVIE_FEED.len;
        const sp = MOVIE_FEED[i];
        if (k > 0) try w.writeAll(",");
        try w.print(
            \\{{"id":"{s}:{d}","ids":{{"tmdb":{d}}},"kind":"{s}","title":"{s}","year":{d},"certification":"{s}","runtime_mins":{d},
            \\"overview":"After the war, a weary captain fights his way home across seas ruled by gods and monsters.",
            \\"genres":["Adventure","Drama"],"backdrop_path":"/sim/backdrop/feed{d}","trailer_youtube_key":"k{d}",
            \\"clearlogo_path":"/sim/logo/feed{d}",
            \\"palette":{{"focus_rgb":[{d},{d},{d}],"ambient_rgb":[{d},{d},{d}],"on_focus_rgb":[8,8,8]}}}}
        , .{ kind, 1000 + i, 1000 + i, kind, sp.title, sp.year, sp.cert, sp.mins, i, i, i, sp.rgb[0], sp.rgb[1], sp.rgb[2], sp.amb[0], sp.amb[1], sp.amb[2] });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

/// Poster wall mixing textless key art (raw AniList covers, `poster_has_title: false`) with titled
/// posters, served as the current Genres feed so it lands on screen.
fn buildTextlessPosterFeedJson(allocator: std.mem.Allocator, feed: []const u8) ![]u8 {
    const titles = [_][]const u8{
        "Frieren: Beyond Journey's End", "The Apothecary Diaries", "Dandadan",         "Dungeon Meshi",
        "Kaiju No. 8",                   "Blue Lock",              "Solo Leveling",    "Spy x Family",
        "Mushoku Tensei",                "Oshi no Ko",             "Bocchi the Rock!", "Vinland Saga",
    };
    var list: std.Io.Writer.Allocating = .init(allocator);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"Anime\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[", .{feed});
    for (titles, 0..) |t, i| {
        if (i > 0) try w.writeAll(",");
        try w.print(
            \\{{"id":"al:{d}","kind":"anime","title":"{s}","year":2024,"overview":"","poster_path":"/sim/poster/textless{d}",
            \\"poster_has_title":{s},{s}"palette":{{"focus_rgb":[150,170,200],"ambient_rgb":[16,20,30],"on_focus_rgb":[8,8,8]}}}}
        , .{
            154587 + i,
            t,
            i % 4,
            if (i % 3 == 1) "true" else "false",
            // Textless posters 0 and 3 are mid-episode: their captions must clear the progress pill.
            if (i == 0 or i == 3) "\"progress\":{\"position_secs\":640,\"duration_secs\":1440,\"percent\":44.0,\"watched\":false}," else "",
        });
    }
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

fn buildTvFeedJson(allocator: std.mem.Allocator) ![]u8 {
    return allocator.dupe(u8,
        \\{"feed":"trending_tv","title":"Trending Shows","section":"tv","page":1,"has_more":false,"items":[
        \\ {"id":"series:77001","ids":{"tmdb":77001},"kind":"series","title":"The Glass Coast","year":2024,"certification":"TV-MA","rating":8.5,
        \\  "overview":"A lighthouse keeper's daughter returns to a coastal town where the tide hides a decades-old secret.",
        \\  "clearlogo_path":"/sim/logo/glasscoast","backdrop_path":"/sim/backdrop/glasscoast",
        \\  "palette":{"focus_rgb":[96,150,168],"ambient_rgb":[14,26,30],"on_focus_rgb":[8,12,16]}},
        \\ {"id":"series:77002","ids":{"tmdb":77002},"kind":"series","title":"Paper Kingdoms","year":2025,"certification":"TV-14","rating":7.9,"overview":"",
        \\  "palette":{"focus_rgb":[200,160,110],"ambient_rgb":[36,26,16],"on_focus_rgb":[8,12,16]}}
        \\]}
    );
}

/// Painterly procedural "film still": graded sky, hot key light, layered silhouettes, grain.
fn paintStill(out: []u8, w: usize, h: usize, seed: u32, focus: [3]u8, ambient: [3]u8) void {
    const fr = @as(f32, @floatFromInt(focus[0])) / 255.0;
    const fg = @as(f32, @floatFromInt(focus[1])) / 255.0;
    const fb = @as(f32, @floatFromInt(focus[2])) / 255.0;
    const ar = @as(f32, @floatFromInt(ambient[0])) / 255.0;
    const ag = @as(f32, @floatFromInt(ambient[1])) / 255.0;
    const ab = @as(f32, @floatFromInt(ambient[2])) / 255.0;
    const sx = 0.55 + 0.25 * hashF(seed +% 3);
    const sy = 0.30 + 0.15 * hashF(seed +% 7);
    const fw: f32 = @floatFromInt(w);
    const fh: f32 = @floatFromInt(h);
    const ph = hashF(seed +% 13) * 6.28;
    for (0..h) |yi| {
        const v = (@as(f32, @floatFromInt(yi)) + 0.5) / fh;
        for (0..w) |xi| {
            const u = (@as(f32, @floatFromInt(xi)) + 0.5) / fw;
            const dx = (u - sx) * (fw / fh);
            const dy = v - sy;
            const d = @sqrt(dx * dx + dy * dy);
            const key = @exp(-d * 3.2) * 0.95 + @exp(-d * 11.0) * 0.6;
            var r = ar * (1.3 - v * 0.6) + fr * key;
            var g = ag * (1.3 - v * 0.6) + fg * key * 0.92;
            var b = ab * (1.3 - v * 0.6) + fb * key * 0.85;
            const ridge = 0.62 + 0.06 * @sin(u * 5.0 + ph) + 0.03 * @sin(u * 13.0 + ph * 2.0);
            if (v > ridge) {
                r *= 0.32;
                g *= 0.30;
                b *= 0.30;
            }
            const ridge2 = 0.78 + 0.04 * @cos(u * 7.0 + ph);
            if (v > ridge2) {
                r *= 0.5;
                g *= 0.5;
                b *= 0.5;
            }
            const grain = (hashF(@truncate((yi *% 73856093) ^ (xi *% 19349663) ^ @as(usize, seed))) - 0.5) * 0.03;
            const off = (yi * w + xi) * 4;
            out[off + 0] = @intFromFloat(std.math.clamp((r / (1.0 + r * 0.5) + grain) * 255.0, 0.0, 255.0));
            out[off + 1] = @intFromFloat(std.math.clamp((g / (1.0 + g * 0.5) + grain) * 255.0, 0.0, 255.0));
            out[off + 2] = @intFromFloat(std.math.clamp((b / (1.0 + b * 0.5) + grain) * 255.0, 0.0, 255.0));
            out[off + 3] = 255;
        }
    }
}

/// Portrait painted art with no text: a stand-in for textless AniList key art.
fn uploadPosterArt(allocator: std.mem.Allocator, eng: *engine_mod.VelvetEngine, key: []const u8, seed: u32, focus: [3]u8, ambient: [3]u8) !void {
    const w: usize = 300;
    const h: usize = 450;
    const buf = try allocator.alloc(u8, w * h * 4);
    defer allocator.free(buf);
    paintStill(buf, w, h, seed, focus, ambient);
    eng.uploadTextureRgba(key, @intCast(w), @intCast(h), buf);
}

fn uploadStill(allocator: std.mem.Allocator, eng: *engine_mod.VelvetEngine, key: []const u8, seed: u32, focus: [3]u8, ambient: [3]u8) !void {
    const w: usize = 480;
    const h: usize = 270;
    const buf = try allocator.alloc(u8, w * h * 4);
    defer allocator.free(buf);
    paintStill(buf, w, h, seed, focus, ambient);
    eng.uploadTextureRgba(key, @intCast(w), @intCast(h), buf);
}

/// Rasterizes a spaced uppercase wordmark into a white straight-alpha RGBA "Clearlogo" texture.
fn uploadLogo(allocator: std.mem.Allocator, eng: *engine_mod.VelvetEngine, key: []const u8, label: []const u8, px: f32, spacing: f32) !void {
    var info: stbtt.stbtt_fontinfo = undefined;
    if (stbtt.stbtt_InitFont(&info, FONT_BOLD_BYTES.ptr, 0) == 0) return error.FontInitFailed;
    const scale = stbtt.stbtt_ScaleForPixelHeight(&info, px);
    var asc: c_int = 0;
    var desc: c_int = 0;
    var lg: c_int = 0;
    stbtt.stbtt_GetFontVMetrics(&info, &asc, &desc, &lg);
    var width: f32 = 0;
    for (label) |ch| {
        var adv: c_int = 0;
        var lsb: c_int = 0;
        stbtt.stbtt_GetCodepointHMetrics(&info, ch, &adv, &lsb);
        width += @as(f32, @floatFromInt(adv)) * scale + spacing;
    }
    const pad: usize = 8;
    const w: usize = @as(usize, @intFromFloat(@ceil(width))) + pad * 2;
    const h: usize = @as(usize, @intFromFloat(@ceil(@as(f32, @floatFromInt(asc - desc)) * scale))) + pad * 2;
    const alpha = try allocator.alloc(u8, w * h);
    defer allocator.free(alpha);
    @memset(alpha, 0);
    const baseline: f32 = @as(f32, @floatFromInt(asc)) * scale + @as(f32, @floatFromInt(pad));
    var pen: f32 = @floatFromInt(pad);
    const glyph = try allocator.alloc(u8, 512 * 512);
    defer allocator.free(glyph);
    for (label) |ch| {
        var x0: c_int = 0;
        var y0: c_int = 0;
        var x1: c_int = 0;
        var y1: c_int = 0;
        stbtt.stbtt_GetCodepointBitmapBox(&info, ch, scale, scale, &x0, &y0, &x1, &y1);
        const gw: usize = @intCast(@max(0, x1 - x0));
        const gh: usize = @intCast(@max(0, y1 - y0));
        if (gw > 0 and gh > 0 and gw <= 512 and gh <= 512) {
            stbtt.stbtt_MakeCodepointBitmap(&info, glyph.ptr, @intCast(gw), @intCast(gh), @intCast(gw), scale, scale, ch);
            const ox: i32 = @as(i32, @intFromFloat(pen)) + x0;
            const oy: i32 = @as(i32, @intFromFloat(baseline)) + y0;
            for (0..gh) |gy| {
                for (0..gw) |gx| {
                    const tx = ox + @as(i32, @intCast(gx));
                    const ty = oy + @as(i32, @intCast(gy));
                    if (tx < 0 or ty < 0 or tx >= w or ty >= h) continue;
                    const di = @as(usize, @intCast(ty)) * w + @as(usize, @intCast(tx));
                    alpha[di] = @max(alpha[di], glyph[gy * gw + gx]);
                }
            }
        }
        var adv: c_int = 0;
        var lsb: c_int = 0;
        stbtt.stbtt_GetCodepointHMetrics(&info, ch, &adv, &lsb);
        pen += @as(f32, @floatFromInt(adv)) * scale + spacing;
    }
    const rgba = try allocator.alloc(u8, w * h * 4);
    defer allocator.free(rgba);
    for (0..w * h) |i| {
        rgba[i * 4 + 0] = 250;
        rgba[i * 4 + 1] = 246;
        rgba[i * 4 + 2] = 238;
        rgba[i * 4 + 3] = alpha[i];
    }
    eng.uploadTextureRgba(key, @intCast(w), @intCast(h), rgba);
}

/// Background shown wherever the engine leaves alpha < 1 (the native SurfaceView on device).
pub const ImageBg = struct {
    pixels: []const u8, // RGBA, top row first
    w: usize,
    h: usize,
    rect: [4]f32, // x, y, w, h in 1920x1080 (cover-fit)
};

pub const Composite = union(enum) { none, cinema_still, image: ImageBg };

/// Reads back the FBO; `cinema_still` composites the engine's RGBA over a simulated SurfaceView frame
/// wherever alpha < 1 (verifying zero-copy punch-through), after asserting alpha at `probe`.
pub fn capturePng(
    allocator: std.mem.Allocator,
    fbo: gl.GLuint,
    out_path: []const u8,
    mode: Composite,
    probe: ?[2]usize,
) !void {
    return capturePngEx(allocator, fbo, out_path, mode, probe, .{ 0, 0 });
}

/// `capturePng` whose probe expects alpha within `expect_alpha` (inclusive). Deliberate veils over
/// live video (Credit Dark 0.30, House Lights 0.82) must dim the SurfaceView, never cover it.
pub fn capturePngEx(
    allocator: std.mem.Allocator,
    fbo: gl.GLuint,
    out_path: []const u8,
    mode: Composite,
    probe: ?[2]usize,
    expect_alpha: [2]u8,
) !void {
    const flipped = try kiln_png.readFramebufferRgba(allocator, fbo, SIM_W, SIM_H);
    defer allocator.free(flipped);

    if (probe) |pt| {
        const off = (pt[1] * @as(usize, @intCast(SIM_W)) + pt[0]) * 4;
        const got = flipped[off + 3];
        if (expect_alpha[1] == 0) {
            std.debug.print("  [velvet-sim] alpha at ({d},{d}) = {d} (expected 0 for SurfaceView punch-through)\n", .{ pt[0], pt[1], got });
        } else {
            std.debug.print("  [velvet-sim] alpha at ({d},{d}) = {d} (expected {d}..{d}: veil over live video)\n", .{ pt[0], pt[1], got, expect_alpha[0], expect_alpha[1] });
        }
        if (got < expect_alpha[0] or got > expect_alpha[1]) return error.VideoHoleNotTransparent;
    }

    if (mode == .image) {
        const bg = mode.image;
        for (0..@intCast(SIM_H)) |yi| {
            for (0..@intCast(SIM_W)) |xi| {
                const off = (yi * @as(usize, @intCast(SIM_W)) + xi) * 4;
                if (flipped[off + 3] == 255) continue;
                var bgc = [3]f32{ 0.0, 0.0, 0.0 };
                const fx = @as(f32, @floatFromInt(xi)) + 0.5;
                const fy = @as(f32, @floatFromInt(yi)) + 0.5;
                if (fx >= bg.rect[0] and fx < bg.rect[0] + bg.rect[2] and fy >= bg.rect[1] and fy < bg.rect[1] + bg.rect[3]) {
                    // cover-fit sample
                    const iw: f32 = @floatFromInt(bg.w);
                    const ih: f32 = @floatFromInt(bg.h);
                    const k = @max(bg.rect[2] / iw, bg.rect[3] / ih);
                    const ox = (bg.rect[2] - iw * k) * 0.5;
                    const oy = (bg.rect[3] - ih * k) * 0.5;
                    const sx: usize = @intFromFloat(std.math.clamp((fx - bg.rect[0] - ox) / k, 0.0, iw - 1.0));
                    const sy: usize = @intFromFloat(std.math.clamp((fy - bg.rect[1] - oy) / k, 0.0, ih - 1.0));
                    const so = (sy * bg.w + sx) * 4;
                    for (0..3) |ci| bgc[ci] = @as(f32, @floatFromInt(bg.pixels[so + ci])) / 255.0;
                }
                const a = @as(f32, @floatFromInt(flipped[off + 3])) / 255.0;
                for (0..3) |ci| {
                    // Framebuffer RGB is already premultiplied by alpha (SRC_ALPHA blending onto a 0,0,0,0 clear).
                    const fgc = @as(f32, @floatFromInt(flipped[off + ci])) / 255.0;
                    flipped[off + ci] = @intFromFloat(std.math.clamp((fgc + bgc[ci] * (1.0 - a)) * 255.0, 0.0, 255.0));
                }
                flipped[off + 3] = 255;
            }
        }
    }

    if (mode == .cinema_still) {
        const fw: f32 = @floatFromInt(SIM_W);
        const fh: f32 = @floatFromInt(SIM_H);
        for (0..@intCast(SIM_H)) |yi| {
            const v = @as(f32, @floatFromInt(yi)) / fh;
            for (0..@intCast(SIM_W)) |xi| {
                const off = (yi * @as(usize, @intCast(SIM_W)) + xi) * 4;
                if (flipped[off + 3] == 255) continue;
                const u = @as(f32, @floatFromInt(xi)) / fw;
                var bg_r: f32 = 0.015;
                var bg_g: f32 = 0.014;
                var bg_b: f32 = 0.012;
                if (v > 0.11 and v < 0.89) {
                    const dx = (u - 0.64) * 1.77;
                    const dy = v - 0.44;
                    const d = @sqrt(dx * dx + dy * dy);
                    const sun = @exp(-d * 2.4) * 0.85 + @exp(-d * 7.5) * 0.55;
                    const horizon = @exp(-@abs(v - 0.56) * 8.0) * 0.35;
                    bg_r = 0.08 + sun * 0.92 + horizon * 0.68;
                    bg_g = 0.06 + sun * 0.52 + horizon * 0.34;
                    bg_b = 0.07 + sun * 0.24 + (1.0 - v) * 0.10;
                    const dune = 0.60 + 0.045 * @sin(u * 6.2) + 0.02 * @cos(u * 14.0);
                    if (v > dune) {
                        bg_r *= 0.30;
                        bg_g *= 0.26;
                        bg_b *= 0.30;
                    }
                    bg_r = bg_r / (1.0 + bg_r * 0.55);
                    bg_g = bg_g / (1.0 + bg_g * 0.55);
                    bg_b = bg_b / (1.0 + bg_b * 0.55);
                }
                const a = @as(f32, @floatFromInt(flipped[off + 3])) / 255.0;
                for (0..3) |ci| {
                    const fgc = @as(f32, @floatFromInt(flipped[off + ci])) / 255.0;
                    const bgc = switch (ci) {
                        0 => bg_r,
                        1 => bg_g,
                        else => bg_b,
                    };
                    // Premultiplied framebuffer RGB: fg + bg * (1 - a) (no double alpha).
                    flipped[off + ci] = @intFromFloat(std.math.clamp((fgc + bgc * (1.0 - a)) * 255.0, 0.0, 255.0));
                }
                flipped[off + 3] = 255;
            }
        }
    }

    const png_bytes = try kiln_png.encodePng(allocator, SIM_W, SIM_H, flipped);
    defer allocator.free(png_bytes);
    try std.Io.Dir.cwd().writeFile(io, .{ .sub_path = out_path, .data = png_bytes });
}

// ---------------------------------------------------------------- Wave 3A fixture
const W3aFilm = struct {
    id: []const u8,
    title: []const u8,
    year: u16,
    mins: u16,
    dir: []const u8,
    watched: ?[]const u8 = null,
    print: bool = false,
    rgb: [3]u8,
    amb: [3]u8,
};

const W3A_FILMS = [_]W3aFilm{
    .{ .id = "movie:329865", .title = "Arrival", .year = 2016, .mins = 116, .dir = "Denis Villeneuve", .watched = "2024-03-09T21:00:00Z", .print = true, .rgb = .{ 168, 176, 182 }, .amb = .{ 22, 26, 30 } },
    .{ .id = "movie:181886", .title = "Enemy", .year = 2013, .mins = 91, .dir = "Denis Villeneuve", .rgb = .{ 214, 176, 82 }, .amb = .{ 40, 32, 12 } },
    .{ .id = "movie:17431", .title = "Moon", .year = 2009, .mins = 97, .dir = "Duncan Jones", .rgb = .{ 196, 196, 188 }, .amb = .{ 20, 20, 20 } },
    .{ .id = "movie:264660", .title = "Ex Machina", .year = 2014, .mins = 108, .dir = "Alex Garland", .rgb = .{ 120, 168, 128 }, .amb = .{ 14, 28, 18 } },
    .{ .id = "movie:244786", .title = "Whiplash", .year = 2014, .mins = 107, .dir = "Damien Chazelle", .rgb = .{ 210, 132, 54 }, .amb = .{ 36, 18, 8 } },
    .{ .id = "movie:398818", .title = "Columbus", .year = 2017, .mins = 104, .dir = "Kogonada", .rgb = .{ 132, 164, 196 }, .amb = .{ 16, 22, 32 } },
    .{ .id = "movie:693134", .title = "Dune: Part Two", .year = 2024, .mins = 166, .dir = "Denis Villeneuve", .watched = "2024-03-16T20:00:00Z", .print = true, .rgb = .{ 214, 150, 84 }, .amb = .{ 44, 26, 12 } },
    .{ .id = "movie:438631", .title = "Dune", .year = 2021, .mins = 155, .dir = "Denis Villeneuve", .watched = "2021-10-23T20:00:00Z", .rgb = .{ 198, 160, 110 }, .amb = .{ 38, 28, 16 } },
    .{ .id = "movie:335984", .title = "Blade Runner 2049", .year = 2017, .mins = 164, .dir = "Denis Villeneuve", .rgb = .{ 226, 128, 64 }, .amb = .{ 46, 20, 10 } },
    .{ .id = "movie:273481", .title = "Sicario", .year = 2015, .mins = 121, .dir = "Denis Villeneuve", .rgb = .{ 188, 150, 104 }, .amb = .{ 34, 24, 14 } },
    .{ .id = "movie:146233", .title = "Prisoners", .year = 2013, .mins = 153, .dir = "Denis Villeneuve", .rgb = .{ 128, 140, 148 }, .amb = .{ 16, 18, 20 } },
    .{ .id = "movie:157336", .title = "Interstellar", .year = 2014, .mins = 169, .dir = "Christopher Nolan", .watched = "2025-01-04T21:00:00Z", .rgb = .{ 176, 168, 150 }, .amb = .{ 22, 22, 20 } },
    .{ .id = "movie:27205", .title = "Inception", .year = 2010, .mins = 148, .dir = "Christopher Nolan", .rgb = .{ 104, 136, 168 }, .amb = .{ 12, 18, 26 } },
    .{ .id = "movie:155", .title = "The Dark Knight", .year = 2008, .mins = 152, .dir = "Christopher Nolan", .rgb = .{ 92, 108, 132 }, .amb = .{ 10, 12, 18 } },
    .{ .id = "movie:391713", .title = "Lady Bird", .year = 2017, .mins = 94, .dir = "Greta Gerwig", .rgb = .{ 220, 150, 140 }, .amb = .{ 40, 22, 20 } },
    .{ .id = "movie:666277", .title = "Past Lives", .year = 2023, .mins = 106, .dir = "Celine Song", .rgb = .{ 150, 176, 210 }, .amb = .{ 18, 24, 34 } },
};

/// Discovery with the Tonight lenses leading Movies › Lists (as `series.rs` orders them).
const W3A_DISCOVERY_JSON =
    \\{"categories":[
    \\ {"id":"genre:movie:878","label":"Sci-Fi","group":"genre","section":"movies"},
    \\ {"id":"tonight:ends_before:movies","label":"Ends Before 11 PM","group":"list","section":"movies"},
    \\ {"id":"tonight:under95:movies","label":"Under 95 Minutes","group":"list","section":"movies"},
    \\ {"id":"boxoffice_movies","label":"Box Office Top 10","group":"list","section":"movies"},
    \\ {"id":"top_rated_movies","label":"Top Rated","group":"list","section":"movies"},
    \\ {"id":"tonight:miniseries:tv","label":"One-Weekend Miniseries","group":"list","section":"tv"}
    \\]}
;

fn w3aItems(w: anytype, picks: []const usize) !void {
    for (picks, 0..) |pi, k| {
        const f = W3A_FILMS[pi];
        if (k > 0) try w.writeAll(",");
        try w.print(
            \\{{"id":"{s}","kind":"movie","title":"{s}","year":{d},"runtime_mins":{d},"director":"{s}",
            \\"overview":"","genres":["Drama"],"poster_path":"/sim/poster/w3a{d}","poster_has_title":false,
            \\"backdrop_path":"/sim/backdrop/w3a{d}","trailer_youtube_key":"w3a{d}",
            \\"palette":{{"focus_rgb":[{d},{d},{d}],"ambient_rgb":[{d},{d},{d}],"on_focus_rgb":[8,8,8]}}
        , .{ f.id, f.title, f.year, f.mins, f.dir, pi, pi, pi, f.rgb[0], f.rgb[1], f.rgb[2], f.amb[0], f.amb[1], f.amb[2] });
        if (f.print) try w.writeAll(",\"print_ready\":\"4K ready\"");
        if (f.watched) |when| {
            try w.print(",\"progress\":{{\"position_secs\":{d},\"duration_secs\":{d},\"percent\":100.0,\"watched\":true,\"last_played\":\"{s}\"}}", .{ @as(u32, f.mins) * 60, @as(u32, f.mins) * 60, when });
        }
        try w.writeAll("}");
    }
}

fn w3aFeedJson(allocator: std.mem.Allocator, feed: []const u8, picks: []const usize) ![]u8 {
    var list: std.Io.Writer.Allocating = .init(allocator);
    errdefer list.deinit();
    const w = &list.writer;
    try w.print("{{\"feed\":\"{s}\",\"title\":\"Ends Before 11 PM\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[", .{feed});
    try w3aItems(w, picks);
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

fn w3aWallJson(allocator: std.mem.Allocator, role: []const u8, id: []const u8, name: []const u8, picks: []const usize) ![]u8 {
    var list: std.Io.Writer.Allocating = .init(allocator);
    errdefer list.deinit();
    const w = &list.writer;
    var watched: usize = 0;
    for (picks) |pi| {
        if (W3A_FILMS[pi].watched != null) watched += 1;
    }
    try w.print("{{\"role\":\"{s}\",\"kind\":\"person\",\"id\":\"{s}\",\"name\":\"{s}\",\"total\":{d},\"watched\":{d},\"enriched\":true,\"items\":[", .{ role, id, name, picks.len, watched });
    try w3aItems(w, picks);
    try w.writeAll("]}");
    return list.toOwnedSlice();
}

const W3A_ARRIVAL_CONNECTIONS =
    \\{"media_id":"movie:329865","connections":[
    \\ {"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":7},
    \\ {"role":"scored_by","kind":"person","id":"tmdb:person:71348","name":"Jóhann Jóhannsson","titles":3},
    \\ {"role":"produced_by","kind":"studio","id":"tmdb:company:491","name":"FilmNation Entertainment","titles":4}]}
;

const W3A_DUNE2_CONNECTIONS =
    \\{"media_id":"movie:693134","connections":[
    \\ {"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":7},
    \\ {"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer","titles":6},
    \\ {"role":"produced_by","kind":"studio","id":"tmdb:company:923","name":"Legendary Pictures","titles":12},
    \\ {"role":"in_collection","kind":"collection","id":"tmdb:collection:726871","name":"Dune","titles":2},
    \\ {"role":"similar_to","kind":"work","id":"movie:335984","name":"Blade Runner 2049","titles":12}]}
;

/// Down from Play through the action rows (and any Remove row) onto the Connection Strip.
fn w3aDownToStrip(sim: *Sim) void {
    for (0..6) |_| {
        if (sim.eng.state.focus_zone == .detail_connections) return;
        sim.dpad(.down);
    }
}

/// Quick Library filters: both pills, the menu on a tag list wider than its row, and the
/// wall no title is left on.
fn libraryFilterShots(sim: *Sim, allocator: std.mem.Allocator, eng: *engine_mod.VelvetEngine) !void {
    eng.setDiscoveryJson("{\"categories\":[],\"library\":{\"enabled\":true,\"library_only\":false,\"sections\":[\"movies\",\"tv\",\"anime\"]}}");
    const app = eng.mutableState();
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(core.Section, app.drawerSections(), .library) orelse return error.LibraryMissing;
    sim.dpad(.select);
    const wall = try buildShelfFeedJson(allocator, "library:all", "My Library", "library", "movie", 0, 12);
    defer allocator.free(wall);
    eng.setFeedJson(wall, false);
    eng.setLibraryFacetsJson(
        \\{"section":"all","genres":["Action","Adventure","Animation","Comedy","Crime","Documentary","Drama","Family","Fantasy","Horror","Mystery","Noir","Romance","Science Fiction","Thriller","Western"],
        \\ "tags":["Christmas","Date Night","Directed by women","Kids","Rainy Day","Watched with Dad"],
        \\ "sources":[{"id":"adapter:jf","label":"Jellyfin"},{"id":"local:nas","label":"Living Room NAS"}]}
    );
    sim.dpad(.up);
    app.focusLibraryFilterPill();
    sim.settle(30);
    try sim.shot("library_filter_pill.png", .none, null);

    sim.dpad(.select);
    sim.dpad(.right);
    sim.dpad(.select); // Unwatched
    eng.setFeedJson(wall, false);
    sim.dpad(.down);
    for (0..12) |_| sim.dpad(.right); // Noir
    sim.settle(30);
    if (!app.libraryFiltersOpen()) return error.LibraryFilterNotOpen;
    try sim.shot("library_filter_menu.png", .none, null);

    sim.dpad(.select);
    sim.dpad(.down);
    sim.settle(10);
    try sim.shot("library_filter_menu_two.png", .none, null);
    eng.setFeedJson("{\"feed\":\"library:all\",\"title\":\"My Library\",\"section\":\"library\",\"page\":1,\"has_more\":false,\"items\":[]}", false);
    sim.dpad(.back);
    sim.dpad(.left);
    sim.dpad(.left);
    sim.settle(30);
    if (!app.libraryFilteredEmpty()) return error.LibraryFilterNotEmpty;
    try sim.shot("library_filter_empty.png", .none, null);
    sim.dpad(.home);
}

/// Library 2.0: more tabs than fit, an open folder card in both orders, and the extras of a film
/// with connections and of a show.
fn libraryFolderShots(sim: *Sim, eng: *engine_mod.VelvetEngine) !void {
    eng.setDiscoveryJson(
        \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies","tv","anime"],"has_collections":true,"custom_tabs":[
        \\ {"id":"kids","label":"Kids"},{"id":"home","label":"Home Videos"},{"id":"concerts","label":"Concerts & Festivals Recorded Live"},{"id":"doc","label":"Documentaries"}]}}
    );
    const app = eng.mutableState();
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(core.Section, app.drawerSections(), .library) orelse return error.LibraryMissing;
    sim.dpad(.select);
    app.setTopTabIndex(6);
    eng.setFeedJson(
        \\{"feed":"library:custom:home","title":"Home Videos","section":"library","page":1,"has_more":false,"items":[
        \\ {"id":"collection:local:home:0011223344556677","kind":"movie","title":"Summer at the Lake House 2026","overview":"7 videos","poster_path":"/sim/poster/w3a0","backdrop_path":"/sim/backdrop/w3a0"},
        \\ {"id":"collection:local:home:0011223344556678","kind":"movie","title":"Birthdays","overview":"4 videos","poster_path":"/sim/poster/w3a1"},
        \\ {"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"runtime_mins":166,"overview":"Paul Atreides unites with the Fremen.","poster_path":"/sim/poster/w3a2","backdrop_path":"/sim/backdrop/w3a2"},
        \\ {"id":"series:95396","kind":"series","title":"Severance","year":2022,"ids":{"tmdb":95396},"overview":"Mark leads a team whose memories have been surgically divided.","poster_path":"/sim/poster/w3a3","backdrop_path":"/sim/backdrop/w3a3"}]}
    , false);
    app.focus_zone = .content_grid;
    sim.settle(30);
    try sim.shot("library_custom_tab.png", .none, null);

    sim.dpad(.select);
    if (app.screen_mode != .collection) return error.FolderNotOpen;
    eng.setCollectionJson(
        \\{"id":"collection:local:home:0011223344556677","title":"Summer at the Lake House 2026","count":7,"items":[
        \\ {"media_id":"local:1","title":"Arrival","filename":"1.mp4","duration_secs":184,"added_at":"2026-06-01T10:00:00Z","still_path":"/sim/backdrop/w3a0","progress":{"percent":100,"watched":true}},
        \\ {"media_id":"local:2","title":"First swim of the year, and the dog that would not come out of the water","filename":"2.mp4","duration_secs":1754,"added_at":"2026-06-02T10:00:00Z","still_path":"/sim/backdrop/w3a1","progress":{"position_secs":620,"percent":35.3,"watched":false}},
        \\ {"media_id":"local:3","title":"Campfire","filename":"3.mp4","duration_secs":4310,"added_at":"2026-06-03T10:00:00Z"},
        \\ {"media_id":"local:4","title":"Fireworks","filename":"4.mp4","duration_secs":402,"added_at":"2026-07-04T22:00:00Z","still_path":"/sim/backdrop/w3a2"},
        \\ {"media_id":"local:5","title":"GOPR0231","filename":"5.mp4","added_at":"2026-07-05T10:00:00Z"},
        \\ {"media_id":"local:6","title":"GOPR0232","filename":"6.mp4","duration_secs":61,"added_at":"2026-07-05T11:00:00Z"},
        \\ {"media_id":"local:7","title":"Packing up","filename":"7.mp4","duration_secs":95,"added_at":"2026-07-06T10:00:00Z"}]}
    , app.collection.gen);
    sim.dpad(.down);
    sim.settle(30);
    try sim.shot("library_folder.png", .none, null);
    for (0..9) |_| sim.dpad(.down);
    sim.settle(30);
    try sim.shot("library_folder_end.png", .none, null);
    for (0..9) |_| sim.dpad(.up);
    sim.dpad(.select);
    sim.settle(30);
    if (app.collection.order != .added) return error.FolderNotSorted;
    try sim.shot("library_folder_sort.png", .none, null);
    sim.dpad(.back);

    const extras =
        \\"extras":[
        \\ {"id":"local:a","title":"The Sound of Arrakis","kind":"behind_the_scenes","duration_secs":1260,"progress":{"position_secs":410,"percent":32.5,"watched":false}},
        \\ {"id":"local:b","title":"Arena, extended","kind":"deleted_scene","duration_secs":214,"progress":{"percent":100,"watched":true}},
        \\ {"id":"local:c","title":"Denis Villeneuve and Hans Zimmer in conversation","kind":"interview","duration_secs":2712},
        \\ {"id":"local:d","title":"Gag Reel","kind":"extra"}]}
    ;
    sim.dpad(.right);
    sim.dpad(.right);
    sim.dpad(.long_select);
    sim.settle(5);
    eng.setConnectionsJson(W3A_DUNE2_CONNECTIONS);
    eng.setExtrasJson("{\"id\":\"movie:693134\"," ++ extras, app.extras_gen);
    for (0..10) |_| sim.dpad(.down);
    sim.settle(30);
    if (app.focus_zone != .detail_extras) return error.ExtrasNotFocused;
    try sim.shot("detail_extras.png", .none, null);
    sim.dpad(.back);

    sim.dpad(.right);
    sim.dpad(.select);
    if (app.screen_mode != .series_detail) return error.SeriesNotOpen;
    eng.setSeriesJson(
        \\{"item":{"id":"series:95396","kind":"series","title":"Severance","year":2022,"ids":{"tmdb":95396},"overview":"Mark leads a team whose memories have been surgically divided."},
        \\ "seasons":[{"season_number":1,"name":"Season 1","episode_count":2}],"active_season":1,"episodes":[
        \\ {"season":1,"episode":1,"title":"Good News About Hell","runtime_mins":57,"overview":"Mark is promoted."},
        \\ {"season":1,"episode":2,"title":"Half Loop","runtime_mins":53,"overview":"The team trains Helly."}],
    ++ "\n" ++ extras);
    sim.dpad(.down);
    sim.dpad(.down);
    sim.settle(40);
    if (app.focus_zone != .series_extras) return error.ExtrasNotFocused;
    try sim.shot("series_extras.png", .none, null);
    sim.dpad(.home);
}

/// Smart playlists in Collections: the row with focus on a playlist, more of them than fit with the
/// open one in the middle, and one that is empty.
fn libraryShelfShots(sim: *Sim, eng: *engine_mod.VelvetEngine) !void {
    eng.setDiscoveryJson(
        \\{"categories":[],"library":{"enabled":true,"library_only":true,"sections":["movies","tv","anime"],"has_collections":true,"shelves":[
        \\ {"id":"new","label":"New to You"},{"id":"noir","label":"Noir Nights"},{"id":"short","label":"Under 100 Minutes"},
        \\ {"id":"restored","label":"4K Restorations & Criterion Editions We Own"},{"id":"rewatch","label":"Rewatch Pile"},{"id":"kids","label":"Saturday Morning Cartoons"},
        \\ {"id":"villeneuve","label":"Denis Villeneuve"},{"id":"nineties","label":"Nineties Thrillers"},{"id":"halloween","label":"Halloween"},
        \\ {"id":"winter","label":"Winter Comfort"},{"id":"docs","label":"Documentaries"},{"id":"miniseries","label":"Miniseries"}]}}
    );
    const app = eng.mutableState();
    app.openDrawer();
    app.drawer_idx = std.mem.findScalar(core.Section, app.drawerSections(), .library) orelse return error.LibraryMissing;
    sim.dpad(.select);
    while (app.activeLibraryTabKind() != .collections) sim.dpad(.right);
    sim.dpad(.down);
    sim.dpad(.right);
    const items =
        \\ {"id":"movie:693134","kind":"movie","title":"Dune: Part Two","year":2024,"runtime_mins":166,"overview":"Paul Atreides unites with the Fremen.","poster_path":"/sim/poster/w3a2","backdrop_path":"/sim/backdrop/w3a2"},
        \\ {"id":"series:95396","kind":"series","title":"Severance","year":2022,"ids":{"tmdb":95396},"overview":"Mark leads a team.","poster_path":"/sim/poster/w3a3","backdrop_path":"/sim/backdrop/w3a3"},
        \\ {"id":"movie:1","kind":"movie","title":"Arrival","year":2016,"poster_path":"/sim/poster/w3a0"},
        \\ {"id":"movie:2","kind":"movie","title":"Sicario","year":2015,"poster_path":"/sim/poster/w3a1"}]}
    ;
    eng.setFeedJson("{\"feed\":\"library:shelf:new\",\"items\":[" ++ items, false);
    sim.settle(30);
    if (app.focus_zone != .category_strip) return error.PlacesNotFocused;
    try sim.shot("library_shelf.png", .none, null);
    for (0..5) |_| sim.dpad(.right);
    eng.setFeedJson("{\"feed\":\"library:shelf:kids\",\"items\":[" ++ items, false);
    sim.dpad(.down);
    sim.settle(30);
    try sim.shot("library_shelf_wall.png", .none, null);
    sim.dpad(.up);
    sim.dpad(.right);
    eng.setFeedJson("{\"feed\":\"library:shelf:villeneuve\",\"items\":[]}", false);
    sim.settle(30);
    try sim.shot("library_shelf_empty.png", .none, null);
    sim.dpad(.home);
}

/// Wave 3A captures: the Tonight lens with its bold reason, the Detail Connection Strip with
/// focus, and the full-screen Connection Wall (stable origin strip + Champagne dot).
fn wave3aShots(sim: *Sim, allocator: std.mem.Allocator, eng: *engine_mod.VelvetEngine) !void {
    for (W3A_FILMS, 0..) |f, i| {
        const poster = try std.fmt.allocPrint(allocator, "/sim/poster/w3a{d}", .{i});
        defer allocator.free(poster);
        try uploadPosterArt(allocator, eng, poster, @intCast(i * 6151 + 101), f.rgb, f.amb);
        const still = try std.fmt.allocPrint(allocator, "/sim/backdrop/w3a{d}", .{i});
        defer allocator.free(still);
        try uploadStill(allocator, eng, still, @intCast(i * 7907 + 59), f.rgb, f.amb);
    }
    // 8:47 PM with Lights out at 11:00 PM: 123 minutes less the 10-minute margin → 120.
    eng.state.clock.setFixedDate(20, 47, 2026, 11, 29, 0);
    eng.setDiscoveryJson(W3A_DISCOVERY_JSON);
    sim.dpad(.home);
    sim.settle(10);
    eng.mutableState().list_idx = 0;
    sim.dpad(.up); // tabs
    for (0..4) |_| sim.dpad(.right); // Lists
    sim.settle(10);
    if (eng.state.endsBeforeBudget() != 120) return error.TonightBudgetMismatch;
    const lens = try w3aFeedJson(allocator, "tonight:fits:movies:120", &.{ 0, 1, 2, 3, 4, 5, 14, 15 });
    defer allocator.free(lens);
    eng.setFeedJson(lens, false);
    sim.dpad(.down); // strip (Ends Before 11 PM)
    sim.dpad(.down); // grid: Arrival
    sim.settle(40);
    if (eng.state.tonightLens() != .ends_before) return error.TonightLensNotActive;
    try sim.shot("w3a_tonight_lens.png", .none, null);

    // Arrival → Detail → strip → Denis Villeneuve's wall → Dune: Part Two → its strip.
    sim.dpad(.long_select);
    sim.settle(10);
    eng.setConnectionsJson(W3A_ARRIVAL_CONNECTIONS);
    if (eng.state.screen_mode != .detail) return error.DetailNotOpen;
    w3aDownToStrip(sim);
    if (eng.state.focus_zone != .detail_connections) return error.StripNotFocused;
    sim.dpad(.select);
    sim.settle(4);
    if (eng.state.screen_mode != .connection_wall) return error.WallNotOpen;
    const villeneuve = try w3aWallJson(allocator, "directed_by", "tmdb:person:137427", "Denis Villeneuve", &.{ 6, 7, 8, 0, 9, 10, 1 });
    defer allocator.free(villeneuve);
    eng.setConnectionWallJson(villeneuve);
    sim.settle(30);
    for (0..3) |_| sim.dpad(.left); // Arrival → Dune: Part Two
    sim.dpad(.select);
    sim.settle(10);
    eng.setConnectionsJson(W3A_DUNE2_CONNECTIONS);
    w3aDownToStrip(sim);
    sim.settle(30);
    if (eng.state.focus_zone != .detail_connections) return error.StripNotFocused;
    try sim.shot("w3a_detail_connection_strip.png", .none, null);

    // MUSIC BY Hans Zimmer → wall; the strip is all of Dune: Part Two's connections, in order.
    sim.dpad(.right);
    sim.dpad(.select);
    sim.settle(4);
    const zimmer = try w3aWallJson(allocator, "scored_by", "tmdb:person:947", "Hans Zimmer", &.{ 6, 7, 8, 11, 12, 13 });
    defer allocator.free(zimmer);
    eng.setConnectionWallJson(zimmer);
    sim.settle(40);
    if (eng.state.wallStrip().len != 5 or eng.state.wall.strip_active != 1) return error.WallStripMissing;
    try sim.shot("w3a_connection_wall.png", .none, null);
    sim.dpad(.up);
    sim.settle(24);
    try sim.shot("w3a_connection_wall_siblings.png", .none, null);

    // Back walks the trail to Dune: Part Two with MUSIC BY still focused; Home collapses it.
    sim.dpad(.back);
    sim.settle(10);
    if (eng.state.screen_mode != .detail or eng.state.detail_conn_idx != 1) return error.TrailDidNotRestoreDetail;
    sim.dpad(.home);
    sim.settle(10);
    if (eng.state.trail_len != 0 or eng.state.screen_mode != .browse) return error.HomeDidNotCollapseTrail;
}

const Sim = struct {
    allocator: std.mem.Allocator,
    eng: *engine_mod.VelvetEngine,
    fbo: gl.GLuint,
    media_dir: []const u8,
    count: usize = 0,
    peak_elements: usize = 0,

    fn dpad(self: *Sim, a: core.DpadAction) void {
        self.eng.onDpad(@backingInt(a));
    }

    fn settle(self: *Sim, frames: usize) void {
        for (0..frames) |_| {
            self.eng.frame(1.0 / 60.0);
            self.peak_elements = @max(self.peak_elements, self.eng.ui.elementCount());
        }
        while (self.eng.pollCommand()) |c| self.allocator.free(c);
    }

    fn checkTransparentPlayback(self: *Sim) !void {
        const state = self.eng.mutableState();
        state.deinit();
        state.* = core.AppState.init(self.allocator);
        state.section = .settings;
        state.reduced_motion = true;
        self.eng.setPlaybackState(true, false, 1, 100, "Stress test", "4K");
        self.settle(1);
        // Steady OSD auto-hide rides the 4 Hz slow tick (bit 3) rather than pinning 60 fps (bit 0).
        if ((self.eng.frame_status & 8) == 0 or (self.eng.frame_status & 1) != 0) return error.MissingOsdTimerStatus;
        self.eng.state.playback.osd_timer = 0;
        self.eng.state.osd_alpha.snap(0);
        self.eng.state.pushCommand("{}");
        self.eng.frame(1.0 / 60.0);
        if (self.eng.frame_status != 6 or self.eng.renderer.draws != 0) return error.MissingTransparentIdleStatus;
        var pixel: [4]u8 = undefined;
        gl.glReadPixels(0, 0, 1, 1, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, &pixel);
        if (pixel[3] != 0) return error.TransparentIdleDidNotClear;
        var found_command = false;
        while (self.eng.pollCommand()) |command| {
            defer self.allocator.free(command);
            found_command = found_command or std.mem.eql(u8, command, "{}");
        }
        if (!found_command) return error.MissingCommand;
        // Second frame while transparent still clears any stale swapped back-buffer
        // to alpha=0 without running Clay layout or issuing draw calls.
        gl.glClearColor(0, 0, 0, 1);
        gl.glClear(gl.GL_COLOR_BUFFER_BIT);
        self.eng.frame(1.0 / 60.0);
        gl.glReadPixels(0, 0, 1, 1, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, &pixel);
        if (self.eng.frame_status != 4 or self.eng.renderer.draws != 0 or pixel[3] != 0) return error.TransparentIdleRenderedAgain;
        self.eng.setPlaybackState(false, false, 0, 0, "", "");
        self.settle(1);
        if (self.eng.frame_status & 4 != 0) return error.TransparentIdleDidNotExit;
        std.debug.print("[velvet-sim] Hidden playback cleared stale back buffers with 0 draws and resumed drawing on exit\n", .{});
    }

    fn shot(self: *Sim, name: []const u8, mode: Composite, probe: ?[2]usize) !void {
        return self.shotVeiled(name, mode, probe, .{ 0, 0 });
    }

    fn shotVeiled(self: *Sim, name: []const u8, mode: Composite, probe: ?[2]usize, expect_alpha: [2]u8) !void {
        const p = try std.fmt.allocPrint(self.allocator, "{s}/{s}", .{ self.media_dir, name });
        defer self.allocator.free(p);
        try capturePngEx(self.allocator, self.fbo, p, mode, probe, expect_alpha);
        self.count += 1;
        std.debug.print("[velvet-sim] Wrote {s} ({d} Clay elements, {d} draws, {d} text batches)\n", .{ p, self.eng.ui.elementCount(), self.eng.renderer.draws, self.eng.renderer.text_draws });
    }
};

/// Host-only simulator Io (set once in `main`; never compiled into the Android `.so`).
var io: std.Io = undefined;

pub fn main(init: std.process.Init) !void {
    const allocator = std.heap.c_allocator;
    io = init.io;
    const args = try init.minimal.args.toSlice(init.arena.allocator());
    var real_art_dir: ?[]const u8 = null;
    var preload_atlas = false;
    var output_dir: ?[]const u8 = null;
    var ai: usize = 1;
    while (ai < args.len) : (ai += 1) {
        if (std.mem.eql(u8, args[ai], "--real-art") and ai + 1 < args.len) {
            real_art_dir = args[ai + 1];
            ai += 1;
        } else if (std.mem.eql(u8, args[ai], "--preload-atlas")) {
            preload_atlas = true;
        } else if (std.mem.eql(u8, args[ai], "--output-dir")) {
            if (ai + 1 >= args.len) return error.MissingOutputDirectory;
            output_dir = args[ai + 1];
            ai += 1;
        }
    }
    const media_dir = if (output_dir) |dir| try allocator.dupe(u8, dir) else try resolveMediaDir(allocator);
    defer allocator.free(media_dir);
    try std.Io.Dir.cwd().createDirPath(io, media_dir);
    if (real_art_dir) |dir| return @import("sim_real_art.zig").run(allocator, io, dir, media_dir);

    var headless = try EglHeadless.init(.{ .width = SIM_W, .height = SIM_H });
    defer headless.deinit();

    const renderer_str = gl.glGetString(gl.GL_RENDERER);
    if (renderer_str != null) {
        std.debug.print("[velvet-sim] Headless EGL + GLES ready: {s}\n", .{std.mem.span(renderer_str)});
    }

    if (preload_atlas) {
        const atlas_mod = @import("../render/text.zig");
        const thread = try std.Thread.spawn(.{}, struct {
            fn preload() void {
                atlas_mod.preloadAtlas() catch @panic("atlas preload failed");
            }
        }.preload, .{});
        defer thread.join();
        try atlas_mod.preloadAtlas();
    }
    const eng = try engine_mod.VelvetEngine.init(allocator, SIM_W, SIM_H);
    var engine_needs_cleanup = true;
    defer if (engine_needs_cleanup) eng.deinit();
    // Kiln's uploadGl times header parse + takePreloaded (<0.05 ms hit vs ~2.5+ ms LZ4 inflate).
    if (preload_atlas and eng.renderer.text_atlas.inflate_ns > 500_000) return error.PreloadedAtlasNotConsumed;
    std.debug.print("[velvet-sim] Text atlas rows used: {d}/{d}, dropped glyphs: {d}\n", .{ eng.renderer.text_atlas.used_rows, eng.renderer.text_atlas.height, eng.renderer.text_atlas.overflow_glyphs });

    if (eng.renderer.text_atlas.overflow_glyphs != 0) return error.AtlasDroppedGlyphs;

    var sim = Sim{ .allocator = allocator, .eng = eng, .fbo = headless.fbo, .media_dir = media_dir };

    // Deterministic living-room clock (8:42 PM)
    eng.state.clock.setFixed(20, 42);

    // Simulated brain artwork: painterly backdrops/stills + rasterized Clearlogos
    for (MOVIE_FEED, 0..) |sp, i| {
        const key = try std.fmt.allocPrint(allocator, "/sim/backdrop/feed{d}", .{i});
        defer allocator.free(key);
        try uploadStill(allocator, eng, key, @intCast(i * 7919 + 17), sp.rgb, sp.amb);
    }
    try uploadStill(allocator, eng, "/sim/backdrop/constantine", 4242, .{ 226, 128, 58 }, .{ 52, 22, 10 });
    try uploadStill(allocator, eng, "/sim/backdrop/seabeast", 777, .{ 72, 168, 204 }, .{ 12, 32, 42 });
    try uploadStill(allocator, eng, "/sim/backdrop/saltroad", 31337, .{ 214, 196, 160 }, .{ 40, 34, 26 });
    try uploadStill(allocator, eng, "/sim/backdrop/glasscoast", 9090, .{ 96, 150, 168 }, .{ 14, 26, 30 });
    for (1..9) |ep| {
        const key = try std.fmt.allocPrint(allocator, "/sim/still/{d}", .{ep});
        defer allocator.free(key);
        try uploadStill(allocator, eng, key, @intCast(ep * 104729), .{ 96 + @as(u8, @intCast(ep * 12)), 150, 168 - @as(u8, @intCast(ep * 8)) }, .{ 14, 26, 30 });
    }
    try uploadLogo(allocator, eng, "/sim/logo/feed0", "THE ODYSSEY", 132, 22);
    try uploadLogo(allocator, eng, "/sim/logo/constantine", "CONSTANTINE", 120, 16);
    try uploadLogo(allocator, eng, "/sim/logo/glasscoast", "THE GLASS COAST", 110, 14);

    eng.setHomeJson(SIM_HOME_JSON);
    eng.setDiscoveryJson(SIM_DISCOVERY_JSON);
    sim.settle(30);

    // 1. Continue Watching (3-col 16:9 wall)
    try sim.shot("v2-continue.png", .none, null);

    // 2. Browse: Movies -> Trending feed (6-col infinite poster wall)
    sim.dpad(.up);
    sim.dpad(.right);
    const trending = try buildMovieFeedJson(allocator, "trending_movies", "Trending Now", 0, 18);
    defer allocator.free(trending);
    eng.setFeedJson(trending, false);
    sim.dpad(.down);
    sim.settle(40);
    try sim.shot("v2-browse.png", .none, null);

    // 3. Drawer slid open over Browse (Left from column 0)
    sim.dpad(.left);
    sim.settle(24);
    try sim.shot("v2-drawer.png", .none, null);
    sim.dpad(.right);
    sim.settle(16);

    // 4. Genres tab with inline category strip
    sim.dpad(.up);
    sim.dpad(.right);
    sim.dpad(.right);
    sim.dpad(.down); // strip
    sim.dpad(.right);
    sim.dpad(.right); // Sci-Fi
    const genre = try buildMovieFeedJson(allocator, "genre:movie:878", "Sci-Fi", 5, 12);
    defer allocator.free(genre);
    eng.setFeedJson(genre, false);
    sim.settle(30);
    try sim.shot("v2-genres.png", .none, null);

    // 4b. Textless key art (`poster_has_title == false`) carries the quiet Projection Room title
    //     scrim; titled posters stay pure artwork.
    const poster_hues = [_][3]u8{ .{ 120, 160, 210 }, .{ 210, 120, 140 }, .{ 120, 190, 150 }, .{ 220, 180, 110 } };
    for (poster_hues, 0..) |hue, i| {
        const key = try std.fmt.allocPrint(allocator, "/sim/poster/textless{d}", .{i});
        defer allocator.free(key);
        try uploadPosterArt(allocator, eng, key, @intCast(i * 6151 + 3), hue, .{ 16, 18, 24 });
    }
    const textless = try buildTextlessPosterFeedJson(allocator, "genre:movie:878");
    defer allocator.free(textless);
    eng.setFeedJson(textless, false);
    sim.dpad(.down); // into the wall: first (textless) poster focused
    sim.settle(30);
    try sim.shot("v2-textless-posters.png", .none, null);
    sim.dpad(.back); // grid -> strip (one tier)
    sim.settle(10);

    // 4c. Movies -> Studios (slot 3 promoted from the Brain's TMDb shelves): the A24 strip tier
    //     (`Back  Tabs` / `Switch studio`), the A24 wall (`Back  A24`), an empty shelf and a pending one.
    sim.dpad(.up); // strip -> tabs
    while (eng.state.tab != .popular) sim.dpad(.left);
    std.debug.assert(std.mem.eql(u8, eng.state.tabLabel(.popular), "Studios"));
    sim.dpad(.down); // tier 2: studio strip on A24
    const a24 = try buildMovieFeedJson(allocator, "studio:movie:41077", "A24", 3, 18);
    defer allocator.free(a24);
    eng.setFeedJson(a24, false);
    sim.settle(30);
    try sim.shot("v2-movies-studios-strip.png", .none, null);
    sim.dpad(.down); // tier 3: the A24 wall
    sim.settle(30);
    try sim.shot("v2-movies-studios.png", .none, null);
    sim.dpad(.back); // wall -> strip
    sim.dpad(.right); // Searchlight: still arriving
    sim.settle(20);
    try sim.shot("v2-movies-studios-waiting.png", .none, null);
    sim.dpad(.right); // Focus Features answers with nothing
    const empty_shelf = try buildMovieFeedJson(allocator, "studio:movie:10146", "Focus Features", 0, 0);
    defer allocator.free(empty_shelf);
    eng.setFeedJson(empty_shelf, false);
    sim.settle(30);
    try sim.shot("v2-movies-studios-empty.png", .none, null);
    sim.dpad(.left);
    sim.dpad(.left); // back on A24 (strip tier) for the drawer hop below
    sim.settle(10);

    // 5. Seasons & Episodes: TV Shows -> Trending -> OK on a series
    sim.dpad(.long_select); // drawer from strip (MENU)
    sim.dpad(.down);
    sim.dpad(.select); // TV Shows
    while (eng.state.focus_zone != .top_tabs) sim.dpad(.up); // grid -> strip -> tabs
    while (eng.state.tab != .trending) sim.dpad(.left);
    const tvfeed = try buildTvFeedJson(allocator);
    defer allocator.free(tvfeed);
    eng.setFeedJson(tvfeed, false);
    sim.dpad(.down);
    sim.dpad(.select);
    eng.setSeriesJson(SIM_SERIES_JSON);
    sim.settle(40);
    try sim.shot("v2-episodes.png", .none, null);
    sim.dpad(.back);
    sim.settle(10);

    // 5b. TV Shows -> Networks: the HBO wall (`Back  HBO`), then the strip tier (`Switch network`).
    while (eng.state.focus_zone != .top_tabs) sim.dpad(.up);
    sim.dpad(.right); // Trending -> Networks
    std.debug.assert(std.mem.eql(u8, eng.state.tabLabel(.popular), "Networks"));
    sim.dpad(.down); // tier 2: network strip on HBO
    const hbo = try buildShelfFeedJson(allocator, "network:tv:49|3186", "HBO", "tv", "series", 6, 18);
    defer allocator.free(hbo);
    eng.setFeedJson(hbo, false);
    sim.dpad(.down); // tier 3: the HBO wall
    sim.settle(30);
    try sim.shot("v2-series-networks.png", .none, null);
    sim.dpad(.back); // wall -> strip
    sim.settle(20);
    try sim.shot("v2-series-networks-strip.png", .none, null);
    // The strip scrolled to its end: left-edge fade, `Paramount+` whole, Adult Swim still arriving.
    while (eng.state.popular_strip_idx + 1 < eng.state.categoryCount(.popular)) sim.dpad(.right);
    sim.settle(30);
    try sim.shot("v2-series-networks-strip-end.png", .none, null);

    // 6. Resume Cue (The Cue) over Browse + Detail & Auto-Trailer sheet:
    //    Movies -> Continue Watching -> OK opens The Cue; Back returns to grid; long-press opens Detail.
    sim.dpad(.left);
    while (eng.state.focus_zone != .drawer) sim.dpad(.left);
    sim.dpad(.up);
    sim.dpad(.select); // Movies
    while (eng.state.focus_zone != .top_tabs) sim.dpad(.up);
    while (eng.state.tab != .continue_watching) sim.dpad(.left);
    sim.dpad(.down);
    sim.settle(10);
    sim.dpad(.select); // Open The Cue on Constantine (25.4% in progress)
    sim.settle(25);
    try sim.shot("v2-resume-prompt.png", .none, null);
    sim.dpad(.back); // Cancel cleanly back to Continue Watching grid
    sim.settle(15);
    sim.dpad(.long_select);
    sim.settle(20);
    try sim.shot("v2-detail-loading.png", .none, null);
    // Shell reports the framed trailer surface live (1:37 / 2:18)
    eng.setPlaybackState(false, false, 97.0, 138.0, "", "TRAILER");
    sim.settle(10);
    const stage = core.state.TRAILER_STAGE_RECT;
    const stage_center = [2]usize{ @intFromFloat(stage[0] + stage[2] * 0.5), @intFromFloat(stage[1] + stage[3] * 0.5) };
    try sim.shot("v2-detail-trailer.png", .cinema_still, stage_center);

    // 7. Source Picker (Choose Source) with inline two-stop Cue row
    sim.dpad(.right);
    sim.dpad(.select);
    eng.setStreamsJson(SIM_STREAMS_JSON);
    sim.settle(25);
    try sim.shot("v2-source-picker.png", .none, null);

    // 8. Transparent Playback OSD (selecting a source plays immediately from the inline Cue's chosen stop)
    sim.dpad(.select);
    eng.setPlaybackState(true, false, 3420.0, 7260.0, "Constantine", "4K  ·  Dolby Vision  ·  HEVC  ·  AC-3 5.1  ·  Optical native");
    sim.settle(20);
    try sim.shot("v2-playback-osd.png", .cinema_still, .{ 960, 540 });
    eng.setPlaybackState(false, false, 0, 0, "", "");
    sim.settle(10);
    sim.dpad(.back); // close detail sheet
    sim.settle(10);

    // 9. On-screen Search (drawer -> Search, type "SA", results arrive)
    sim.dpad(.left);
    while (eng.state.focus_zone != .drawer) sim.dpad(.left);
    const search_idx = std.mem.findScalar(core.types.Section, eng.state.drawerSections(), .search) orelse return error.InvalidSection;
    while (eng.state.drawer_idx < search_idx) sim.dpad(.down);
    sim.dpad(.select);
    for (0..3) |_| sim.dpad(.down); // S (row 3, col 0)
    sim.dpad(.select);
    for (0..3) |_| sim.dpad(.up); // A
    sim.dpad(.select);
    eng.setHomeJson(SIM_SEARCH_HOME_JSON);
    sim.dpad(.right); // B (focus ring visible on keyboard)
    sim.settle(30);
    try sim.shot("v2-search.png", .none, null);

    // 10. Settings screens (Audio, Options ladder, Playback, Subtitles live preview, Remote & Brain, System) + Phone Pairing modal
    while (eng.state.focus_zone != .drawer) sim.dpad(.left);
    const settings_idx = std.mem.findScalar(core.types.Section, eng.state.drawerSections(), .settings) orelse return error.InvalidSection;
    while (eng.state.drawer_idx < settings_idx) sim.dpad(.down);
    sim.dpad(.select); // Settings -> Audio category, Row 0 (Audio output)
    eng.setPairingJson(SIM_PAIRING_JSON);
    eng.setSettingsJson(SIM_SETTINGS_JSON);
    sim.settle(25);
    try sim.shot("v2-settings.png", .none, null);

    // Column 3 interactive option ladder focused (Audio output)
    sim.dpad(.right);
    sim.settle(15);
    try sim.shot("v2-settings-options.png", .none, null);
    sim.dpad(.left);

    // Volume leveling inspector: verify both longest truthful "Audio path" values fit cleanly
    sim.dpad(.down); // Volume leveling (Off)
    sim.settle(20);
    try sim.shot("v2-settings-volume-leveling.png", .none, null);
    const SIM_SETTINGS_LEVELING_EARC_JSON =
        \\{"audio_output":"hdmi_earc","resolved_audio_output":"hdmi_earc","volume_leveling":true}
    ;
    eng.setSettingsJson(SIM_SETTINGS_LEVELING_EARC_JSON);
    sim.settle(20);
    try sim.shot("v2-settings-volume-leveling-earc.png", .none, null);
    eng.setSettingsJson(SIM_SETTINGS_JSON);

    // Playback category (Seek step + watching/browsing controls)
    sim.dpad(.left); // Category Rail (Audio)
    sim.dpad(.down); // Playback
    sim.dpad(.right); // row 0 (Seek step)
    sim.settle(20);
    try sim.shot("v2-settings-playback.png", .none, null);
    sim.dpad(.down); // row 1 (Auto-play next episode)
    sim.dpad(.down); // row 2 (Skip intros & recaps)
    sim.dpad(.right); // focus Column 3 option ladder
    sim.settle(20);
    try sim.shot("v2-settings-skip-segments.png", .none, null);
    sim.dpad(.left); // back to Column 2 row 2

    // Lights Out: Off + 7 PM..2 AM every 15 minutes, a 9-row window centered on focus.
    {
        var rows_buf: [core.state.SETTINGS_MAX_ROWS]core.types.SettingsRowId = undefined;
        var guard: usize = 0;
        while (guard < 16) : (guard += 1) {
            const rows = eng.state.settingsRows(&rows_buf);
            if (eng.state.settings_idx < rows.len and rows[eng.state.settings_idx] == .lights_out) break;
            sim.dpad(.down);
        }
        sim.dpad(.right); // the ladder, on the active rung (11:00 PM)
        sim.settle(20);
        if (eng.state.settings_option_idx != 17) return error.LightsOutLadderNotOnActiveRung;
        try sim.shot("tv-settings-lights-out-ladder.png", .none, null);
        sim.dpad(.left);
        sim.settle(5);
    }

    // Subtitles category with true 16:9 calibrated live preview (Minimal default + tight stepped Glass)
    sim.dpad(.left); // Category Rail (Playback)
    sim.dpad(.down); // Subtitles
    sim.dpad(.right); // row 0 (Default subtitles)
    sim.dpad(.down); // row 1 (Preferred language, tucked)
    sim.dpad(.down); // row 2 (Subtitle style = Minimal)
    sim.settle(25);
    try sim.shot("v2-settings-subtitles.png", .none, null);

    // Cycle to Glass and Cinema to capture tight per-row Glass & shaded Cinema previews
    sim.dpad(.select); // Minimal -> Glass
    sim.settle(20);
    try sim.shot("v2-settings-subtitles-glass.png", .none, null);
    sim.dpad(.select); // Glass -> Cinema
    sim.settle(20);
    try sim.shot("v2-settings-subtitles-cinema.png", .none, null);
    // Return to Minimal default before continuing
    sim.dpad(.select); // High Contrast
    sim.dpad(.select); // Minimal

    // Remote & Brain category (inline live QR + pair code) + Phone Pairing modal
    sim.dpad(.left); // Category Rail (Subtitles)
    sim.dpad(.down); // Remote & Brain
    sim.dpad(.right); // row 0 (Phone Remote & pairing)
    sim.settle(25);
    try sim.shot("v2-settings-remote.png", .none, null);

    sim.dpad(.select); // opens Phone Pairing modal
    eng.setPairingJson(SIM_PAIRING_JSON);
    sim.settle(30);
    try sim.shot("v2-pairing.png", .none, null);

    // System category (THIS TV hardware sheet + Maintenance)
    sim.dpad(.back); // close pairing modal
    sim.settle(25); // let pairing overlay finish fading out
    sim.dpad(.left); // Category Rail (Remote & Brain)
    sim.dpad(.down); // System (Rail focused)
    sim.settle(15);
    try sim.shot("v2-settings-rail.png", .none, null);
    sim.dpad(.right); // row 0 (Device & codecs)
    sim.settle(25);
    try sim.shot("v2-settings-system.png", .none, null);
    // About with a newer Brain release cached (GET /api/v1/system/update): quiet row pip + plate.
    eng.setBrainUpdateJson(
        \\{"current_version":"0.2.0","latest_version":"0.3.0","update_available":true,"status":"ok","release_url":"https://github.com/getvelvet/velvet/releases/tag/v0.3.0","enabled":true,"install_kind":"tarball"}
    );
    while (eng.state.focusedSettingsRow() != .about_velvet) sim.dpad(.down);
    sim.settle(25);
    try sim.shot("v2-settings-about-update.png", .none, null);
    while (eng.state.focusedSettingsRow() != .device_codecs) sim.dpad(.up);

    // 11. Playback OSD + Projectionist Rail captures (hydrated labels, 30-track Remux, Chinese-only + Online Search, Live Style)
    const SIM_REMUX_TRACKS_JSON =
        \\{"audio_label":"English · AC-3 5.1","subtitle_label":"English · SDH","text_disabled":false,"active_is_bitmap":true,"unsupported_sub_count":2,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"English","detail":"Full dialogue · Track 1","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:1","label":"English · Forced","detail":"Signs & Songs · Track 2","format":"ASS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":true,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:2","label":"English · SDH","detail":"Hearing impaired · Track 3","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":true,"external":false,"is_bitmap":true},
        \\  {"id":"0:3","label":"English · Commentary","detail":"Director's Commentary · Track 4","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:4","label":"Arabic","detail":"Track 5","format":"PGS","lang":"ar","lang_name":"Arabic","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:5","label":"Chinese (Simplified)","detail":"Track 6","format":"PGS","lang":"zh-Hans","lang_name":"Chinese (Simplified)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:6","label":"Chinese (Traditional)","detail":"Track 7","format":"PGS","lang":"zh-Hant","lang_name":"Chinese (Traditional)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:7","label":"French","detail":"Track 8","format":"PGS","lang":"fr","lang_name":"French","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:8","label":"German","detail":"Track 9","format":"PGS","lang":"de","lang_name":"German","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:9","label":"Italian","detail":"Track 10","format":"PGS","lang":"it","lang_name":"Italian","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:10","label":"Japanese","detail":"Track 11","format":"PGS","lang":"ja","lang_name":"Japanese","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:11","label":"Korean","detail":"Track 12","format":"PGS","lang":"ko","lang_name":"Korean","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:12","label":"Portuguese (Brazil)","detail":"Track 13","format":"PGS","lang":"pt-BR","lang_name":"Portuguese (Brazil)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:13","label":"Spanish","detail":"Track 14","format":"PGS","lang":"es","lang_name":"Spanish","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Optical native · Track 1","lang":"en","selected":true},
        \\  {"id":"1:1","label":"English","codec":"TrueHD 7.1","detail":"Heavy for optical · Track 2","lang":"en","selected":false},
        \\  {"id":"1:2","label":"English · Commentary","codec":"AC-3 2.0","detail":"Optical native · Track 3","lang":"en","selected":false}
        \\]}
    ;
    eng.setPlaybackState(true, false, 1842.0, 7260.0, "Constantine", "4K DV · HEVC · AC-3 5.1 · Optical native");
    eng.setPlaybackTracksJson(SIM_REMUX_TRACKS_JSON);
    sim.dpad(.down); // play_pause
    sim.dpad(.right); // subtitles pill focused
    sim.settle(20);
    try sim.shot("v2-playback-osd-tracks.png", .none, null);

    // Open Projectionist Rail on Subtitles tab
    sim.dpad(.select);
    sim.settle(25);
    try sim.shot("v2-playback-rail-subs.png", .none, null);

    // Switch to Style tab in Projectionist Rail
    sim.dpad(.up); // idx 2
    sim.dpad(.up); // idx 1
    sim.dpad(.up); // idx 0
    sim.dpad(.up); // tabs
    sim.dpad(.right); // Audio
    sim.dpad(.right); // Style
    sim.dpad(.down); // Style row 0
    sim.settle(20);
    try sim.shot("v2-playback-rail-style.png", .none, null);

    // Chinese-only stream case: auto-expanded with Online Search & Switch Source
    const SIM_NO_ENGLISH_JSON =
        \\{"audio_label":"English · AC-3 5.1","subtitle_label":"Chinese (Simplified)","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":false,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"Chinese (Simplified) #1","detail":"Full dialogue · Track 1","format":"SRT","lang":"zh-Hans","lang_name":"Chinese (Simplified)","preferred":false,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:1","label":"Chinese (Simplified) #2","detail":"Bilingual · Track 2","format":"ASS","lang":"zh-Hans","lang_name":"Chinese (Simplified)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false},
        \\  {"id":"0:2","label":"Chinese (Traditional)","detail":"Track 3","format":"SRT","lang":"zh-Hant","lang_name":"Chinese (Traditional)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":false}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Optical native · Track 1","lang":"en","selected":true}
        \\]}
    ;
    eng.setPlaybackTracksJson(SIM_NO_ENGLISH_JSON);
    eng.state.openPlaybackRail(.subtitles);
    sim.settle(20);
    try sim.shot("v2-playback-rail-no-english.png", .none, null);

    // Live text track: switch straight to Style via list-level Right/Right to capture the 2x2 specimen sheet
    sim.dpad(.right); // Audio
    sim.dpad(.right); // Style (Minimal)
    sim.settle(20);
    try sim.shot("v2-playback-rail-style-live.png", .none, null);
    sim.dpad(.select); // Minimal -> Glass (7-row worst case with Plate opacity)
    sim.settle(20);
    try sim.shot("v2-playback-rail-style-live-glass.png", .none, null);
    sim.dpad(.select); // Glass -> Cinema
    sim.settle(20);
    try sim.shot("v2-playback-rail-style-live-cinema.png", .none, null);
    // Return to Minimal default before continuing
    sim.dpad(.select); // High Contrast
    sim.dpad(.select); // Minimal

    // Header worst case: no preferred tracks + active image (PGS) track + unsupported tracks.
    // The eyebrow and right-hand note must both stay inside the 528px rail row.
    const SIM_NO_ENGLISH_BITMAP_JSON =
        \\{"audio_label":"English · AC-3 5.1","subtitle_label":"Chinese (Simplified)","text_disabled":false,"active_is_bitmap":true,"unsupported_sub_count":12,"has_preferred_sub":false,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[
        \\  {"id":"0:0","label":"Chinese (Simplified)","detail":"Track 1","format":"PGS","lang":"zh-Hans","lang_name":"Chinese (Simplified)","preferred":false,"selected":true,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:1","label":"Chinese (Traditional)","detail":"Track 2","format":"PGS","lang":"zh-Hant","lang_name":"Chinese (Traditional)","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:2","label":"Japanese","detail":"Track 3","format":"PGS","lang":"ja","lang_name":"Japanese","preferred":false,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"AC-3 5.1","detail":"Optical native · Track 1","lang":"en","selected":true}
        \\]}
    ;
    eng.setPlaybackTracksJson(SIM_NO_ENGLISH_BITMAP_JSON);
    eng.state.openPlaybackRail(.subtitles);
    sim.settle(20);
    try sim.shot("v2-playback-rail-no-english-bitmap.png", .none, null);

    // Zero selectable tracks case (e.g. anime stream with burned-in/hardcoded subtitles): Subtitles + Style notices
    const SIM_NO_TRACKS_JSON =
        \\{"audio_label":"Japanese · AAC 2.0","subtitle_label":"None","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":false,"preferred_lang_label":"English","external_status":"idle","external_message":"","subtitle_tracks":[],"audio_tracks":[
        \\  {"id":"1:0","label":"Japanese","codec":"AAC 2.0","detail":"Optical downmix · Track 1","lang":"ja","selected":true}
        \\]}
    ;
    eng.setPlaybackTracksJson(SIM_NO_TRACKS_JSON);
    eng.state.openPlaybackRail(.subtitles);
    sim.settle(20);
    try sim.shot("v2-playback-rail-no-tracks.png", .none, null);
    eng.state.openPlaybackRail(.style);
    sim.settle(20);
    try sim.shot("v2-playback-rail-style-no-tracks.png", .none, null);

    eng.setPlaybackState(false, false, 0.0, 0.0, "", "");
    sim.settle(15);

    // 12. Episodic Playback OSD (show + S·E·title header + Down Episodes hint)
    const SIM_PLAYBACK_QUEUE_JSON =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
        \\ "credits_window_secs":300.0,"credits_exact":true,"ended":false,
        \\ "segments":[{"kind":"recap","start":0.0,"end":95.0,"exact":true},{"kind":"intro","start":220.0,"end":440.0,"exact":true}],
        \\ "segments_settled":true,"seekable":true,"suppress_auto_skip":false,
        \\ "current_still_path":"/sim/still/6","backdrop_path":"/sim/backdrop/glasscoast",
        \\ "seasons":[
        \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},
        \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}
        \\ ],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\  {"season":1,"episode":1,"title":"Slack Water","rating":8.1,"overview":"","runtime_mins":52,"still_path":"/sim/still/1","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":2,"title":"The Keeper's Log","overview":"","runtime_mins":48,"still_path":"/sim/still/2","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":3,"title":"Spring Tide","overview":"","runtime_mins":47,"still_path":"/sim/still/3","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":4,"title":"Foghorn","overview":"","runtime_mins":50,"still_path":"/sim/still/4","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":5,"title":"Undertow","rating":8.7,"overview":"","runtime_mins":49,"still_path":"/sim/still/5","progress":{"position_secs":1250.0,"duration_secs":2940.0,"percent":42.5,"watched":false}},
        \\  {"season":1,"episode":6,"title":"What the Water Keeps","rating":9.2,"overview":"","runtime_mins":51,"still_path":"/sim/still/6","progress":{"position_secs":1250.0,"duration_secs":3060.0,"percent":41.0,"watched":false}},
        \\  {"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","runtime_mins":53,"still_path":"/sim/still/7","progress":null},
        \\  {"season":1,"episode":8,"title":"High Water Mark","overview":"","runtime_mins":58,"still_path":"/sim/still/8","progress":null}
        \\ ],
        \\ "next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","still_path":"/sim/still/7","runtime_mins":53,"pre_resolved":true}}
    ;
    const SIM_PLAYBACK_ENDED_JSON =
        \\{"active":true,"series_id":"series:77001","show_title":"The Glass Coast","is_anime":false,
        \\ "current_season":1,"current_episode":6,"episode_title":"What the Water Keeps",
        \\ "credits_window_secs":300.0,"ended":true,
        \\ "current_still_path":"/sim/still/6","backdrop_path":"/sim/backdrop/glasscoast",
        \\ "seasons":[
        \\  {"season_number":1,"name":"Season 1","overview":"","episode_count":8,"poster_path":null},
        \\  {"season_number":2,"name":"Season 2","overview":"","episode_count":6,"poster_path":null}
        \\ ],
        \\ "loaded_season":1,
        \\ "episodes":[
        \\  {"season":1,"episode":5,"title":"Undertow","rating":8.7,"overview":"","runtime_mins":49,"still_path":"/sim/still/5","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":6,"title":"What the Water Keeps","rating":9.2,"overview":"","runtime_mins":51,"still_path":"/sim/still/6","progress":{"percent":100.0,"watched":true}},
        \\  {"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","runtime_mins":53,"still_path":"/sim/still/7","progress":null},
        \\  {"season":1,"episode":8,"title":"High Water Mark","overview":"","runtime_mins":58,"still_path":"/sim/still/8","progress":null}
        \\ ],
        \\ "next_episode":{"season":1,"episode":7,"title":"Lamp Room","overview":"The lighthouse holds one more secret.","still_path":"/sim/still/7","runtime_mins":53,"pre_resolved":true}}
    ;
    eng.setPlaybackState(true, false, 1250.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    eng.setPlaybackQueueJson(SIM_PLAYBACK_QUEUE_JSON);
    sim.dpad(.down); // focus Pause on control bar so resting pills, self-retiring hint, and bottom pull bar all show
    sim.settle(20);
    try sim.shot("v2-playback-osd-episode.png", .cinema_still, .{ 960, 540 });

    // 12b. Peripheral Skip Intro chip (bare video inside intro window, right gutter, clear of captions)
    eng.state.playback.osd_timer = 0.0;
    eng.state.osd_alpha.snap(0.0);
    eng.setPlaybackState(true, false, 245.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    eng.state.playback.osd_timer = 0.0;
    eng.state.osd_alpha.snap(0.0);
    eng.state.syncSkipSegmentVisibility(false);
    sim.settle(20);
    try sim.shot("v2-playback-skip-intro.png", .cinema_still, .{ 960, 540 });

    // 12c. Auto-skip 5s Undo badge (`OK Watch Intro`) in same right-gutter slot
    eng.state.seg_pill_tween.snap(false);
    eng.state.seg_undo_active = true;
    eng.state.seg_undo_kind = .intro;
    eng.state.seg_undo_remaining_secs = 4.2;
    eng.state.seg_undo_tween.snap(true);
    eng.state.focus_zone = .playback_skip_segment;
    sim.settle(5);
    try sim.shot("v2-playback-skip-undo.png", .cinema_still, .{ 960, 540 });
    eng.state.resetSkipSegmentState(true);

    // 13. Peripheral Up Next card (exact credits window, OSD hidden, 8s champagne countdown bar)
    eng.state.playback.osd_timer = 0.0;
    eng.state.osd_alpha.snap(0.0);
    eng.setPlaybackState(true, false, 2860.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    // Advance ~2.8s so the 4px Quiet Champagne progress bar shows a clear partial sweep
    var up_tick: usize = 0;
    while (up_tick < 168) : (up_tick += 1) {
        sim.eng.frame(1.0 / 60.0);
    }
    // Exact credits: Credit Dark's flat 0.30 veil dims (never covers) the video under the card.
    try sim.shotVeiled("v2-playback-up-next.png", .cinema_still, .{ 960, 540 }, .{ 74, 78 });

    // 14. Minimal Bottom Episode Tray (3-step Down: Scrub Bar -> Control Pills -> Episode Tray)
    sim.dpad(.down); // wakes Tier 1 OSD on scrub bar (cancels credits countdown)
    sim.dpad(.down); // moves to control pills (play_pause)
    sim.dpad(.down); // opens Tier 2 Episode Tray
    sim.settle(25);
    try sim.shot("v2-playback-episode-tray.png", .cinema_still, .{ 960, 300 });

    // 14b. The Cue over live video (selecting in-progress Ep 5 hides Episode Tray, leaves center clear)
    sim.dpad(.left); // focus Ep 5 (42.5% in progress)
    sim.dpad(.select); // opens The Cue over live video
    sim.settle(25);
    try sim.shot("v2-resume-prompt-video.png", .cinema_still, .{ 960, 540 });
    sim.dpad(.back); // restores Episode Tray cleanly
    sim.settle(15);

    // 15. Post-Episode Waiting Slate (draining 8s champagne countdown pill)
    eng.state.up_next_countdown_cancelled = false;
    eng.setPlaybackQueueJson(SIM_PLAYBACK_ENDED_JSON);
    eng.setPlaybackState(false, false, 3060.0, 3060.0, "", "");
    // Advance ~2.5s so countdown pill displays partial champagne drain clearly
    var tick: usize = 0;
    while (tick < 150) : (tick += 1) {
        sim.eng.frame(1.0 / 60.0);
    }
    try sim.shot("v2-playback-post-episode.png", .none, null);

    // Clean up playback queue before History captures and layout stress checks
    eng.setPlaybackQueueJson("{\"active\":false}");
    sim.dpad(.back);
    sim.settle(5);

    // 15b. Wave 2A: Living-Room Cinema Craft (House Lights, Credit Dark, Chapter Snap, The Print, sub-sync)
    const W2A_MOVIE_INFO_JSON =
        \\{"chapters":[{"start":0.0,"title":"Prologue"},{"start":402.0,"title":"Chapter 02"},{"start":918.5,"title":"The Half-Breed"},
        \\{"start":1530.0,"title":""},{"start":2244.0,"title":"Hennessy"},{"start":2880.0,"title":"00:48:00.000"},
        \\{"start":3305.0,"title":"Midnite’s Chair"},{"start":3960.0,"title":"Holy Water, Unholy Ground"},{"start":4620.0,"title":"Ravenscar"},
        \\{"start":5310.0,"title":"Mammon"},{"start":6105.0,"title":"Chapter 11"},{"start":6780.0,"title":"Ash"}],
        \\"print":"4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux","print_verified":true}
    ;
    const W2A_EPISODE_INFO_JSON =
        \\{"chapters":[],"print":"4K · Dolby Vision · DD+ 5.1 · WEB-DL","print_verified":false}
    ;
    // The shell sends the Print as the badge only while paused; playing keeps the route truth.
    const w2a_movie_badge = "4K  ·  Dolby Vision P8  ·  TrueHD 7.1  ·  62 Mbps  ·  Remux";
    const w2a_route_badge = "4K  ·  Dolby Vision  ·  HEVC  ·  AC-3 5.1  ·  Optical native";

    // House Lights over a paused movie: veil, PAUSED eyebrow, title, time line, the Print tokens.
    // Chapter chrome is opt-in (Settings › Playback › Chapters); these frames show it on.
    eng.state.chapters_enabled = true;
    eng.setPlaybackState(true, true, 3420.0, 7260.0, "Constantine", w2a_movie_badge);
    eng.setPlaybackInfoJson(W2A_MOVIE_INFO_JSON);
    sim.settle(20);
    eng.state.house_idle_secs = core.state.HOUSE_LIGHTS_ARM_SECS - 0.1;
    sim.settle(150);
    if (!eng.state.houseLightsLit()) return error.HouseLightsDidNotArm;
    try sim.shotVeiled("wave2a-house-lights.png", .cinema_still, .{ 1500, 540 }, .{ 207, 211 });

    // Chapter Snap pill during a pending two-tap skip (Ivory text, champagne border, ticks <= 16).
    sim.dpad(.right); // lifts House Lights only; the press is swallowed
    eng.setPlaybackState(true, false, 3420.0, 7260.0, "Constantine", w2a_route_badge);
    sim.settle(30);
    sim.dpad(.right);
    sim.dpad(.right);
    sim.settle(8);
    try sim.shot("wave2a-chapter-pill.png", .cinema_still, .{ 960, 540 });

    // Chapters control (resting pill names the chapter under the thumb).
    sim.settle(120); // tap commits, linger and settle clear
    sim.dpad(.down); // play_pause
    while (eng.state.playback.osd_control != .chapters) sim.dpad(.right);
    sim.settle(20);
    try sim.shot("wave2a-chapter-control.png", .cinema_still, .{ 960, 540 });

    // Chapters list: Projectionist Rail variant opened on the current chapter.
    sim.dpad(.select);
    sim.settle(25);
    if (!eng.state.playback_rail.chapters) return error.ChapterRailDidNotOpen;
    try sim.shot("wave2a-chapter-list.png", .cinema_still, .{ 960, 540 });
    sim.dpad(.back);
    sim.settle(20);

    // Magnetic Chapter Snap: five quick taps (+5m) from 1:01:10 land on 1:06:00 (Holy Water,
    // Unholy Ground), named on the badge with its tick lit in Champagne.
    eng.setPlaybackState(true, false, 3670.0, 7260.0, "Constantine", w2a_route_badge);
    eng.state.playback.osd_control = .scrub;
    eng.state.wakeOsd();
    sim.settle(20);
    for (0..5) |_| sim.dpad(.right);
    sim.settle(8);
    if (eng.state.playback.skip_snap_chapter != 7) return error.ChapterSnapMissed;
    try sim.shot("tv-chapter-snap.png", .cinema_still, .{ 960, 540 });
    sim.settle(120);

    // Picture tab: a 2.39:1 film offers Fit / Fill as the rail's fourth tab.
    eng.setVideoGeometryJson("{\"aspect\":2.39,\"fit\":\"fit\"}");
    eng.state.openPlaybackRail(.picture);
    sim.settle(25);
    if (eng.state.playback_rail.tab != .picture) return error.PictureTabMissing;
    try sim.shot("tv-picture-tab.png", .cinema_still, .{ 960, 540 });
    sim.dpad(.back);
    sim.settle(20);
    eng.setVideoGeometryJson("{\"aspect\":1.7778,\"fit\":\"fit\"}");

    // The same OSD on a file without chapters: no pill, no Chapters control, no ticks.
    eng.setPlaybackInfoJson("{\"chapters\":[],\"print\":null,\"print_verified\":false}");
    eng.state.playback.osd_control = .scrub;
    eng.state.wakeOsd();
    sim.settle(20);
    try sim.shot("wave2a-osd-no-chapters.png", .cinema_still, .{ 960, 540 });

    // Sub-sync escape row beneath the active timed online track.
    const W2A_SYNC_TRACKS_JSON =
        \\{"audio_label":"English · TrueHD 7.1","subtitle_label":"English · Online","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"loaded","external_message":"","sync_timing":{"available":true,"original":false},"subtitle_tracks":[
        \\  {"id":"0:0","label":"English","detail":"Full dialogue · Track 1","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":false,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"0:1","label":"English · Forced","detail":"Signs & Songs · Track 2","format":"PGS","lang":"en","lang_name":"English","preferred":true,"selected":false,"forced":true,"sdh":false,"external":false,"is_bitmap":true},
        \\  {"id":"ext:os1","label":"English · Online","detail":"Timed to this file · +1.4s","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":false,"external":true,"is_bitmap":false}
        \\],"audio_tracks":[
        \\  {"id":"1:0","label":"English","codec":"TrueHD 7.1","detail":"Track 1","lang":"en","selected":true}
        \\]}
    ;
    eng.setPlaybackTracksJson(W2A_SYNC_TRACKS_JSON);
    eng.state.openPlaybackRail(.subtitles);
    sim.dpad(.down); // active track -> escape row
    sim.settle(25);
    try sim.shot("wave2a-subsync-rail.png", .cinema_still, .{ 960, 540 });
    sim.dpad(.back);
    sim.settle(15);

    // Worst-case control row: a paused, chaptered episode with long track values and
    // "Chapters 107 of 128" must still end clear of the "Down Episodes · Back Hide" hint.
    {
        var info_buf: [8192]u8 = undefined;
        var info_fbs: std.Io.Writer = .fixed(&info_buf);
        const iw = &info_fbs;
        try iw.writeAll("{\"chapters\":[");
        for (0..128) |i| {
            if (i > 0) try iw.writeAll(",");
            try iw.print("{{\"start\":{d}.0,\"title\":\"\"}}", .{i * 23});
        }
        try iw.writeAll("],\"print\":\"4K · Dolby Vision · DD+ 5.1 · WEB-DL\",\"print_verified\":false}");
        const W2A_WORST_TRACKS_JSON =
            \\{"audio_label":"English · TrueHD 7.1 Atmos","subtitle_label":"English SDH · Online","text_disabled":false,"active_is_bitmap":false,"unsupported_sub_count":0,"has_preferred_sub":true,"preferred_lang_label":"English","external_status":"loaded","external_message":"","subtitle_tracks":[
            \\  {"id":"ext:os1","label":"English SDH · Online","detail":"Timed to this file · –0.8s","format":"SRT","lang":"en","lang_name":"English","preferred":true,"selected":true,"forced":false,"sdh":true,"external":true,"is_bitmap":false}
            \\],"audio_tracks":[
            \\  {"id":"1:0","label":"English","codec":"TrueHD 7.1 Atmos","detail":"Track 1","lang":"en","selected":true}
            \\]}
        ;
        eng.setPlaybackState(true, true, 2440.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  DD+ 5.1  ·  WEB-DL");
        eng.setPlaybackQueueJson(SIM_PLAYBACK_QUEUE_JSON);
        eng.setPlaybackInfoJson(info_fbs.buffered());
        eng.setPlaybackTracksJson(W2A_WORST_TRACKS_JSON);
        eng.state.playback.osd_control = .chapters;
        eng.state.wakeOsd();
        sim.settle(20);
        if (!eng.state.chaptersUsable() or eng.state.currentChapterIndex() != 106) return error.WorstCaseChaptersNotLoaded;
        try sim.shot("wave2a-chapter-control-worst.png", .cinema_still, .{ 960, 540 });

        // Exercise the same crowded control row with a roster and both optional pills.
        eng.setHistoryActionJson(SIM_PROFILES);
        defer eng.state.household.deinit(allocator);
        sim.dpad(.right); // Sources
        sim.dpad(.right); // Watching
        sim.settle(2);
        if (eng.state.playback.osd_control != .watching) return error.WatchingUnreachable;
        try sim.shot("playback-watching.png", .cinema_still, .{ 960, 540 });
        sim.dpad(.select);
        sim.dpad(.down);
        sim.settle(2);
        try sim.shot("playback-profiles.png", .cinema_still, null);
        sim.dpad(.select);
        sim.settle(2);
        if (eng.state.household.menu != .confirm or eng.state.household.index != 0) return error.MissingSwitchConfirmation;
        try sim.shot("playback-confirm.png", .cinema_still, null);
        sim.dpad(.select); // Cancel
        eng.setPlaybackInfoJson("{\"chapters\":[],\"print\":null,\"print_verified\":false}");
        eng.setPlaybackQueueJson("{\"active\":false}");
    }

    // House Lights over a paused episode (show title, S · E · title line, release-name Print).
    eng.setPlaybackState(false, false, 0.0, 0.0, "", "");
    sim.settle(15);
    eng.setPlaybackState(true, true, 1250.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    eng.setPlaybackQueueJson(SIM_PLAYBACK_QUEUE_JSON);
    eng.setPlaybackInfoJson(W2A_EPISODE_INFO_JSON);
    sim.settle(20);
    eng.state.house_idle_secs = core.state.HOUSE_LIGHTS_ARM_SECS - 0.1;
    sim.settle(150);
    if (!eng.state.houseLightsLit()) return error.HouseLightsDidNotArm;
    try sim.shotVeiled("wave2a-house-lights-episode.png", .cinema_still, .{ 1500, 540 }, .{ 207, 211 });

    // Credit Dark beneath the exact-credits Up Next card.
    eng.setPlaybackState(true, false, 1250.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    sim.settle(20);
    eng.state.playback.osd_timer = 0.0;
    eng.state.osd_alpha.snap(0.0);
    eng.setPlaybackState(true, false, 2860.0, 3060.0, "The Glass Coast", "4K  ·  Dolby Vision  ·  HEVC  ·  EAC-3 5.1");
    var cd_tick: usize = 0;
    while (cd_tick < 90) : (cd_tick += 1) sim.eng.frame(1.0 / 60.0);
    if (eng.state.credit_dark.level < 0.99) return error.CreditDarkDidNotSettle;
    try sim.shotVeiled("wave2a-credit-dark.png", .cinema_still, .{ 960, 540 }, .{ 74, 78 });
    eng.setPlaybackQueueJson("{\"active\":false}");
    eng.setPlaybackState(false, false, 0.0, 0.0, "", "");
    sim.settle(20);

    // The Print in the Source Picker after the 700 ms dwell (read from the file).
    const W2A_PRINT_STREAMS_JSON =
        \\{"media_id":"movie:9001","title":"Constantine","resolve_id":21,"unsolicited":true,"elapsed_ms":412,"candidates":[
        \\ {"id":"c1","provider":"torrentio","debrid_provider":"realdebrid","raw_title":"Constantine.2005.2160p.UHD.BluRay.REMUX.DV.HDR.HEVC.TrueHD.7.1.Atmos.mkv","direct_url":"velvet-stream:c1","size_bytes":61200000000,"cached":true,"why":1,"optical_badge":"optical_heavy",
        \\  "print":"4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux",
        \\  "parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"TrueHD","channels":"7.1","is_remux":true,"is_webdl":false,"is_cam":false},"score":990},
        \\ {"id":"c2","provider":"comet","debrid_provider":"realdebrid","raw_title":"Constantine.2005.2160p.WEB-DL.DDP5.1.HDR10.HEVC.mkv","direct_url":"velvet-stream:c2","size_bytes":18400000000,"cached":true,"why":2,"optical_badge":"optical_downmix",
        \\  "print":"4K · HDR10 · DD+ 5.1 · WEB-DL",
        \\  "parsed":{"resolution":2160,"codec":"HEVC","hdr":"HDR10","audio":"EAC3","channels":"5.1","is_remux":false,"is_webdl":true,"is_cam":false},"score":930},
        \\ {"id":"c3","provider":"torrentio","debrid_provider":"realdebrid","raw_title":"Constantine.2005.1080p.BluRay.x264.DTS.mkv","direct_url":"velvet-stream:c3","size_bytes":12900000000,"cached":true,"why":0,"optical_badge":"optical_native",
        \\  "print":"1080p · DTS 5.1 · Blu-ray",
        \\  "parsed":{"resolution":1080,"codec":"AVC","hdr":"SDR","audio":"DTS","channels":"5.1","is_remux":false,"is_webdl":false,"is_cam":false},"score":870}
        \\]}
    ;
    eng.setStreamsJson(W2A_PRINT_STREAMS_JSON);
    sim.settle(75);
    if (eng.state.source_picker.printCandidate() == null) return error.PrintSlotDidNotFill;
    try sim.shot("wave2a-picker-print.png", .none, null);
    sim.dpad(.back);
    sim.settle(15);

    // 16. Watch History + Remove / Undo captures
    eng.state.clock.setFixedDate(20, 42, 2026, 11, 29, 0);
    eng.setHomeJson(SIM_HOME_JSON);
    sim.dpad(.home);
    sim.dpad(.up); // top_tabs
    while (eng.state.tab != .history) sim.dpad(.right);
    const SIM_HISTORY_MOVIES_JSON =
        \\{"feed":"history_movies","title":"History","section":"movies","page":1,"has_more":false,"items":[
        \\  {"id":"movie:1000","ids":{"tmdb":1000},"kind":"movie","title":"The Odyssey","year":2026,"certification":"R","runtime_mins":173,
        \\   "overview":"After the war, a weary captain fights his way home across seas ruled by gods and monsters.",
        \\   "genres":["Adventure","Drama"],"director":"Christopher Nolan",
        \\   "backdrop_path":"/sim/backdrop/feed0","clearlogo_path":"/sim/logo/feed0","trailer_youtube_key":"k0",
        \\   "palette":{"focus_rgb":[224,120,52],"ambient_rgb":[56,22,10],"on_focus_rgb":[8,8,8]},
        \\   "progress":{"position_secs":10380,"duration_secs":10380,"percent":100.0,"watched":true,"last_played":"2026-11-28T21:15:00Z"}},
        \\  {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","year":2005,"certification":"R","runtime_mins":121,
        \\   "overview":"An occult detective and a policewoman uncover a war between angels and demons beneath Los Angeles.",
        \\   "genres":["Fantasy","Action","Horror"],"director":"Francis Lawrence",
        \\   "backdrop_path":"/sim/backdrop/constantine","landscape_path":"/sim/backdrop/constantine","clearlogo_path":"/sim/logo/constantine","trailer_youtube_key":"abc",
        \\   "palette":{"focus_rgb":[226,128,58],"ambient_rgb":[52,22,10],"on_focus_rgb":[12,10,16]},
        \\   "progress":{"position_secs":1846,"duration_secs":7260,"percent":25.4,"watched":false,"last_played":"2026-11-27T19:40:00Z"}},
        \\  {"id":"movie:1001","ids":{"tmdb":1001},"kind":"movie","title":"Glass Harbor","year":2026,"certification":"PG-13","runtime_mins":118,
        \\   "overview":"A harbor pilot discovers a drifting freighter carrying no crew and an intact logbook.",
        \\   "genres":["Mystery","Drama"],"backdrop_path":"/sim/backdrop/feed1",
        \\   "palette":{"focus_rgb":[92,140,168],"ambient_rgb":[14,24,32],"on_focus_rgb":[8,8,8]},
        \\   "progress":{"position_secs":7080,"duration_secs":7080,"percent":100.0,"watched":true,"last_played":"2026-11-12T22:00:00Z"}},
        \\  {"id":"movie:1002","ids":{"tmdb":1002},"kind":"movie","title":"Midnight Cartographer","year":2025,"certification":"PG-13","runtime_mins":126,
        \\   "overview":"Two archivists reconstruct a vanished coastline from hand-drawn charts.",
        \\   "genres":["Drama"],"backdrop_path":"/sim/backdrop/feed2",
        \\   "palette":{"focus_rgb":[120,104,168],"ambient_rgb":[22,18,36],"on_focus_rgb":[8,8,8]},
        \\   "progress":{"position_secs":7560,"duration_secs":7560,"percent":100.0,"watched":true,"last_played":"2024-11-12T20:00:00Z"}}
        \\]}
    ;
    eng.setFeedJson(SIM_HISTORY_MOVIES_JSON, false);
    sim.dpad(.down); // enter History poster wall on The Odyssey (watched yesterday)
    sim.settle(30);
    try sim.shot("history_populated.png", .none, null);

    // Move to Constantine (in-progress), open Detail sheet, focus full-width Remove from History
    sim.dpad(.right);
    sim.settle(15);
    sim.dpad(.long_select);
    sim.settle(20);
    sim.dpad(.down); // From Beginning
    sim.dpad(.down); // Remove from History
    sim.settle(20);
    try sim.shot("detail_remove_focused.png", .none, null);

    // Activate Remove from History and settle into in-place Undo state
    sim.dpad(.select);
    eng.setHistoryActionJson("{\"action\":\"remove\",\"ok\":true,\"media_id\":\"movie:9001\",\"removal_id\":\"rm-sim-1\",\"removed_rows\":1}");
    sim.settle(20);
    try sim.shot("detail_undo_in_place.png", .none, null);

    // Close Detail and show Empty History state
    sim.dpad(.back);
    sim.settle(10);
    eng.setFeedJson("{\"feed\":\"history_movies\",\"title\":\"History\",\"section\":\"movies\",\"page\":1,\"has_more\":false,\"items\":[]}", false);
    sim.settle(20);
    try sim.shot("history_empty.png", .none, null);

    try wave3aShots(&sim, allocator, eng);
    try libraryFilterShots(&sim, allocator, eng);
    try libraryFolderShots(&sim, eng);
    try libraryShelfShots(&sim, eng);

    std.debug.print("[velvet-sim] Clay peak across capture frames: {d} elements\n", .{sim.peak_elements});
    try sim.checkTransparentPlayback();
    const ui = eng.ui;
    const atlas = eng.renderer.text_atlas;
    // Destroy the EGL context and spin up a fresh replacement while keeping the engine and CPU layout resources.
    headless.deinit();
    headless = try EglHeadless.init(.{ .width = SIM_W, .height = SIM_H });
    try eng.recreateGl(SIM_W, SIM_H);
    engine_needs_cleanup = false;
    defer eng.deinit();
    if (eng.ui != ui or eng.renderer.text_atlas != atlas or atlas.tex_id == 0)
        return error.RecreatedCpuResources;
    sim.settle(1);
    if (eng.renderer.draws == 0 or gl.glGetError() != gl.GL_NO_ERROR) return error.RecreatedGlResourcesInvalid;
    std.debug.print("[velvet-sim] Context recreation retained Clay and metrics and re-uploaded {s}\n", .{if (atlas.uploaded_compressed) "R11_EAC" else "R8"});

    std.debug.print("[velvet-sim] All {d} v2 captures rendered successfully!\n", .{sim.count});
}
