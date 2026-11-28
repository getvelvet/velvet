const std = @import("std");
const engine_mod = @import("engine.zig");
const core = @import("../core/core.zig");
const gl = @import("../render/gl.zig").c;

const egl = @cImport({
    @cInclude("EGL/egl.h");
    @cInclude("EGL/eglext.h");
});

const stbiw = @cImport({
    @cInclude("stb_image_write.h");
});

const SIM_W: i32 = 1920;
const SIM_H: i32 = 1080;

const SIM_HOME_JSON =
    \\{
    \\  "generated_at": "2026-11-28T02:27:00Z",
    \\  "brain_name": "Velvet Brain",
    \\  "rails": [
    \\    {
    \\      "id": "continue_watching",
    \\      "section": "continue",
    \\      "title": "Continue Watching",
    \\      "card_style": "landscape",
    \\      "items": [
    \\        {
    \\          "id": "movie:9001",
    \\          "ids": { "tmdb": 9001 },
    \\          "kind": "movie",
    \\          "title": "Constantine",
    \\          "year": 2005,
    \\          "premiered": "02/18/2005",
    \\          "overview": "Supernatural exorcist John Constantine helps a skeptical detective uncover a dark demonic conspiracy beneath Los Angeles.",
    \\          "rating": 7.6,
    \\          "runtime_mins": 121,
    \\          "certification": "R",
    \\          "genres": ["Fantasy", "Thriller"],
    \\          "palette": { "focus_rgb": [238, 154, 76], "ambient_rgb": [48, 22, 12], "on_focus_rgb": [12, 10, 16] },
    \\          "progress": { "media_id": "movie:9001", "kind": "movie", "title": "Constantine", "position_secs": 3100, "duration_secs": 7260, "percent": 42.7, "watched": false, "last_played": "2026-11-28T01:00:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:9002",
    \\          "ids": { "tmdb": 9002 },
    \\          "kind": "movie",
    \\          "title": "The Sea Beast",
    \\          "year": 2022,
    \\          "overview": "When a young girl stows away on the ship of a legendary sea monster hunter, they launch an epic journey into uncharted waters.",
    \\          "rating": 7.5,
    \\          "runtime_mins": 115,
    \\          "certification": "PG",
    \\          "genres": ["Animation", "Adventure"],
    \\          "palette": { "focus_rgb": [86, 198, 228], "ambient_rgb": [14, 34, 48], "on_focus_rgb": [8, 12, 18] },
    \\          "progress": { "media_id": "movie:9002", "kind": "movie", "title": "The Sea Beast", "position_secs": 4700, "duration_secs": 6900, "percent": 68.1, "watched": false, "last_played": "2026-11-28T01:10:00Z" }
    \\        },
    \\        {
    \\          "id": "series:9003",
    \\          "ids": { "tmdb": 9003 },
    \\          "kind": "series",
    \\          "title": "Severance",
    \\          "year": 2025,
    \\          "overview": "Mark leads a team of office workers whose memories have been surgically divided between their work and personal lives.",
    \\          "rating": 8.7,
    \\          "runtime_mins": 54,
    \\          "certification": "TV-MA",
    \\          "genres": ["Sci-Fi", "Mystery"],
    \\          "palette": { "focus_rgb": [108, 224, 182], "ambient_rgb": [12, 38, 34], "on_focus_rgb": [8, 16, 14] },
    \\          "progress": { "media_id": "series:9003", "kind": "series", "title": "Severance", "season": 2, "episode": 4, "position_secs": 1180, "duration_secs": 3240, "percent": 36.4, "watched": false, "last_played": "2026-11-28T00:50:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:9004",
    \\          "ids": { "tmdb": 9004 },
    \\          "kind": "movie",
    \\          "title": "Multiverse of Madness",
    \\          "year": 2022,
    \\          "overview": "Doctor Strange traverses mind-bending alternate realities of the Multiverse to confront a mysterious new adversary.",
    \\          "rating": 7.1,
    \\          "runtime_mins": 126,
    \\          "certification": "PG-13",
    \\          "genres": ["Fantasy", "Action"],
    \\          "palette": { "focus_rgb": [226, 86, 114], "ambient_rgb": [46, 14, 24], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "movie:9004", "kind": "movie", "title": "Multiverse of Madness", "position_secs": 5400, "duration_secs": 7560, "percent": 71.4, "watched": false, "last_played": "2026-11-27T23:20:00Z" }
    \\        },
    \\        {
    \\          "id": "anime:9005",
    \\          "ids": { "tmdb": 9005 },
    \\          "kind": "anime",
    \\          "title": "Godzilla: Planet of Monsters",
    \\          "year": 2024,
    \\          "overview": "After twenty thousand years in deep space, humanity returns to reclaim an Earth ruled by colossal kaiju.",
    \\          "rating": 7.8,
    \\          "runtime_mins": 89,
    \\          "certification": "TV-14",
    \\          "genres": ["Anime", "Sci-Fi"],
    \\          "palette": { "focus_rgb": [142, 134, 255], "ambient_rgb": [22, 20, 48], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "anime:9005", "kind": "anime", "title": "Godzilla: Planet of Monsters", "position_secs": 1820, "duration_secs": 5340, "percent": 34.1, "watched": false, "last_played": "2026-11-27T22:15:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:9006",
    \\          "ids": { "tmdb": 9006 },
    \\          "kind": "movie",
    \\          "title": "The War of the Rohirrim",
    \\          "year": 2024,
    \\          "overview": "A sudden attack by Wulf forces Helm Hammerhand and his people to make a daring last stand in the ancient stronghold of the Hornburg.",
    \\          "rating": 7.9,
    \\          "runtime_mins": 134,
    \\          "certification": "PG-13",
    \\          "genres": ["Animation", "Fantasy"],
    \\          "palette": { "focus_rgb": [232, 198, 114], "ambient_rgb": [42, 34, 16], "on_focus_rgb": [14, 12, 8] },
    \\          "progress": { "media_id": "movie:9006", "kind": "movie", "title": "The War of the Rohirrim", "position_secs": 2010, "duration_secs": 8040, "percent": 25.0, "watched": false, "last_played": "2026-11-27T21:10:00Z" }
    \\        },
    \\        {
    \\          "id": "series:9007",
    \\          "ids": { "tmdb": 9007 },
    \\          "kind": "series",
    \\          "title": "Silo",
    \\          "year": 2025,
    \\          "overview": "In a ruined and toxic future, thousands live in a giant silo deep underground governed by strict regulations.",
    \\          "rating": 8.2,
    \\          "runtime_mins": 56,
    \\          "certification": "TV-MA",
    \\          "genres": ["Sci-Fi", "Drama"],
    \\          "palette": { "focus_rgb": [122, 184, 242], "ambient_rgb": [16, 28, 44], "on_focus_rgb": [10, 14, 20] },
    \\          "progress": { "media_id": "series:9007", "kind": "series", "title": "Silo", "season": 2, "episode": 8, "position_secs": 2180, "duration_secs": 3360, "percent": 64.8, "watched": false, "last_played": "2026-11-27T20:10:00Z" }
    \\        },
    \\        {
    \\          "id": "anime:9008",
    \\          "ids": { "tmdb": 9008 },
    \\          "kind": "anime",
    \\          "title": "Frieren: Beyond Journey's End",
    \\          "year": 2024,
    \\          "overview": "After a ten-year quest to defeat the Demon King, elven mage Frieren begins a quiet new journey to understand humanity.",
    \\          "rating": 9.1,
    \\          "runtime_mins": 24,
    \\          "certification": "TV-14",
    \\          "genres": ["Anime", "Fantasy"],
    \\          "palette": { "focus_rgb": [192, 134, 255], "ambient_rgb": [32, 18, 46], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "anime:9008", "kind": "anime", "title": "Frieren", "season": 1, "episode": 19, "position_secs": 720, "duration_secs": 1440, "percent": 50.0, "watched": false, "last_played": "2026-11-27T19:40:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:9009",
    \\          "ids": { "tmdb": 9009 },
    \\          "kind": "movie",
    \\          "title": "Blade Runner 2049",
    \\          "year": 2017,
    \\          "overview": "Young Blade Runner K's discovery of a long-buried secret leads him to track down former Blade Runner Rick Deckard.",
    \\          "rating": 8.0,
    \\          "runtime_mins": 164,
    \\          "certification": "R",
    \\          "genres": ["Sci-Fi", "Neo-Noir"],
    \\          "palette": { "focus_rgb": [244, 146, 82], "ambient_rgb": [48, 24, 14], "on_focus_rgb": [14, 10, 8] },
    \\          "progress": { "media_id": "movie:9009", "kind": "movie", "title": "Blade Runner 2049", "position_secs": 7800, "duration_secs": 9840, "percent": 79.2, "watched": false, "last_played": "2026-11-27T18:10:00Z" }
    \\        }
    \\      ]
    \\    },
    \\    {
    \\      "id": "movies_trending",
    \\      "section": "movies",
    \\      "title": "Movies  ·  Trending Now",
    \\      "card_style": "poster",
    \\      "items": [
    \\        {
    \\          "id": "movie:1001",
    \\          "ids": { "tmdb": 1001 },
    \\          "kind": "movie",
    \\          "title": "You Can See Everything",
    \\          "year": 2026,
    \\          "premiered": "10/16/2026",
    \\          "overview": "Thirty-four days before she is sent to prison, notorious Silicon Valley founder Elizabeth Holmes invites a skeptical documentary film crew to shadow her final weeks of freedom.",
    \\          "rating": 8.4,
    \\          "runtime_mins": 175,
    \\          "certification": "R",
    \\          "director": "Nathan Fielder",
    \\          "genres": ["Documentary"],
    \\          "trailer_youtube_key": "velvet_tr_1001",
    \\          "palette": { "focus_rgb": [238, 162, 78], "ambient_rgb": [46, 26, 12], "on_focus_rgb": [12, 10, 14] }
    \\        },
    \\        {
    \\          "id": "movie:1002",
    \\          "ids": { "tmdb": 1002 },
    \\          "kind": "movie",
    \\          "title": "The Odyssey",
    \\          "year": 2026,
    \\          "premiered": "07/17/2026",
    \\          "overview": "After the fall of Troy, Odysseus embarks on a perilous ten-year voyage across mythic seas, facing sirens, cyclopes, and the wrath of Poseidon to return to Ithaca.",
    \\          "rating": 8.8,
    \\          "runtime_mins": 164,
    \\          "certification": "PG-13",
    \\          "director": "Christopher Nolan",
    \\          "genres": ["Epic", "Adventure"],
    \\          "trailer_youtube_key": "velvet_tr_1002",
    \\          "palette": { "focus_rgb": [228, 86, 106], "ambient_rgb": [48, 14, 22], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "movie:1002", "kind": "movie", "title": "The Odyssey", "position_secs": 9840, "duration_secs": 9840, "percent": 100.0, "watched": true, "last_played": "2026-11-26T20:00:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:1003",
    \\          "ids": { "tmdb": 1003 },
    \\          "kind": "movie",
    \\          "title": "Heart of the Beast",
    \\          "year": 2026,
    \\          "premiered": "09/25/2026",
    \\          "overview": "Stranded deep in the Alaskan wilderness after a catastrophic plane crash, a former Army Special Forces soldier and his retired combat dog fight to survive.",
    \\          "rating": 7.9,
    \\          "runtime_mins": 124,
    \\          "certification": "R",
    \\          "genres": ["Thriller", "Survival"],
    \\          "trailer_youtube_key": "velvet_tr_1003",
    \\          "palette": { "focus_rgb": [78, 206, 232], "ambient_rgb": [12, 34, 46], "on_focus_rgb": [8, 14, 20] }
    \\        },
    \\        {
    \\          "id": "movie:1004",
    \\          "ids": { "tmdb": 1004 },
    \\          "kind": "movie",
    \\          "title": "Wicker",
    \\          "year": 2026,
    \\          "premiered": "11/06/2026",
    \\          "overview": "On a windswept coastal isle, an enigmatic artisan weaves a husband from reeds and seawater, awakening an eerie folklore that grips the entire fishing village.",
    \\          "rating": 8.1,
    \\          "runtime_mins": 118,
    \\          "certification": "R",
    \\          "genres": ["Drama", "Fantasy"],
    \\          "trailer_youtube_key": "velvet_tr_1004",
    \\          "palette": { "focus_rgb": [152, 134, 255], "ambient_rgb": [24, 20, 48], "on_focus_rgb": [248, 247, 252] }
    \\        },
    \\        {
    \\          "id": "movie:1005",
    \\          "ids": { "tmdb": 1005 },
    \\          "kind": "movie",
    \\          "title": "Guarding Stars",
    \\          "year": 2026,
    \\          "premiered": "11/13/2026",
    \\          "overview": "An elite close-protection agent assigned to a reclusive observatory astronomer discovers a signal hidden in winter star charts.",
    \\          "rating": 7.5,
    \\          "runtime_mins": 112,
    \\          "certification": "PG-13",
    \\          "genres": ["Mystery", "Drama"],
    \\          "palette": { "focus_rgb": [112, 224, 178], "ambient_rgb": [14, 38, 32], "on_focus_rgb": [8, 16, 14] }
    \\        },
    \\        {
    \\          "id": "movie:1006",
    \\          "ids": { "tmdb": 1006 },
    \\          "kind": "movie",
    \\          "title": "Spider-Man: Brand New Day",
    \\          "year": 2026,
    \\          "premiered": "07/31/2026",
    \\          "overview": "Starting over in a New York City that no longer remembers Peter Parker, Spider-Man confronts a street-level syndicate armed with stolen alien tech.",
    \\          "rating": 8.6,
    \\          "runtime_mins": 146,
    \\          "certification": "PG-13",
    \\          "genres": ["Action", "Sci-Fi"],
    \\          "palette": { "focus_rgb": [242, 96, 86], "ambient_rgb": [50, 14, 16], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "movie:1006", "kind": "movie", "title": "Spider-Man", "position_secs": 3100, "duration_secs": 8760, "percent": 35.4, "watched": false, "last_played": "2026-11-25T20:00:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:1007",
    \\          "ids": { "tmdb": 1007 },
    \\          "kind": "movie",
    \\          "title": "Dune: Messiah",
    \\          "year": 2026,
    \\          "premiered": "12/18/2026",
    \\          "overview": "Twelve years after ascending the Golden Lion Throne, Paul Atreides faces a conspiracy among the Great Houses and the Bene Gesserit on Arrakis.",
    \\          "rating": 9.0,
    \\          "runtime_mins": 168,
    \\          "certification": "PG-13",
    \\          "genres": ["Sci-Fi", "Epic"],
    \\          "palette": { "focus_rgb": [244, 184, 88], "ambient_rgb": [52, 32, 12], "on_focus_rgb": [14, 10, 6] }
    \\        },
    \\        {
    \\          "id": "movie:1008",
    \\          "ids": { "tmdb": 1008 },
    \\          "kind": "movie",
    \\          "title": "Resident Evil: Zero Hour",
    \\          "year": 2026,
    \\          "premiered": "09/18/2026",
    \\          "overview": "A tactical rescue unit investigates an isolated mountain railway where an Umbrella bio-containment breach has begun.",
    \\          "rating": 7.7,
    \\          "runtime_mins": 114,
    \\          "certification": "R",
    \\          "genres": ["Horror", "Action"],
    \\          "palette": { "focus_rgb": [214, 78, 128], "ambient_rgb": [40, 12, 24], "on_focus_rgb": [248, 247, 252] },
    \\          "progress": { "media_id": "movie:1008", "kind": "movie", "title": "Resident Evil", "position_secs": 6840, "duration_secs": 6840, "percent": 100.0, "watched": true, "last_played": "2026-11-24T20:00:00Z" }
    \\        },
    \\        {
    \\          "id": "movie:1009",
    \\          "ids": { "tmdb": 1009 },
    \\          "kind": "movie",
    \\          "title": "Sunrise on the Reaping",
    \\          "year": 2026,
    \\          "premiered": "11/20/2026",
    \\          "overview": "On the morning of the fiftieth Hunger Games, District 12 braces for twice as many tributes in the Second Quarter Quell.",
    \\          "rating": 8.3,
    \\          "runtime_mins": 152,
    \\          "certification": "PG-13",
    \\          "genres": ["Sci-Fi", "Thriller"],
    \\          "palette": { "focus_rgb": [168, 122, 255], "ambient_rgb": [28, 18, 52], "on_focus_rgb": [248, 247, 252] }
    \\        },
    \\        {
    \\          "id": "movie:1010",
    \\          "ids": { "tmdb": 1010 },
    \\          "kind": "movie",
    \\          "title": "The Social Reckoning",
    \\          "year": 2026,
    \\          "premiered": "10/09/2026",
    \\          "overview": "Inside a sprawling whistleblower investigation that exposes how algorithmic engagement reshaped global elections.",
    \\          "rating": 8.0,
    \\          "runtime_mins": 129,
    \\          "certification": "R",
    \\          "genres": ["Drama", "Biography"],
    \\          "palette": { "focus_rgb": [92, 178, 248], "ambient_rgb": [14, 28, 48], "on_focus_rgb": [10, 14, 22] }
    \\        },
    \\        {
    \\          "id": "movie:1011",
    \\          "ids": { "tmdb": 1011 },
    \\          "kind": "movie",
    \\          "title": "Blade Runner: 2099",
    \\          "year": 2026,
    \\          "premiered": "10/30/2026",
    \\          "overview": "In a neon-drenched Los Angeles on the brink of ecological collapse, a fugitive replicant tracks a vanished architect.",
    \\          "rating": 8.7,
    \\          "runtime_mins": 156,
    \\          "certification": "R",
    \\          "genres": ["Sci-Fi", "Neo-Noir"],
    \\          "palette": { "focus_rgb": [246, 138, 72], "ambient_rgb": [48, 22, 14], "on_focus_rgb": [14, 10, 8] }
    \\        },
    \\        {
    \\          "id": "movie:1012",
    \\          "ids": { "tmdb": 1012 },
    \\          "kind": "movie",
    \\          "title": "Nocturne in Violet",
    \\          "year": 2026,
    \\          "premiered": "11/24/2026",
    \\          "overview": "A concert pianist losing her hearing discovers an acoustic resonance chamber beneath a historic Vienna opera house.",
    \\          "rating": 8.2,
    \\          "runtime_mins": 116,
    \\          "certification": "PG-13",
    \\          "genres": ["Music", "Drama"],
    \\          "palette": { "focus_rgb": [196, 118, 255], "ambient_rgb": [36, 16, 48], "on_focus_rgb": [248, 247, 252] }
    \\        }
    \\      ]
    \\    }
    \\  ]
    \\}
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

const EglHeadless = struct {
    display: egl.EGLDisplay,
    context: egl.EGLContext,
    surface: egl.EGLSurface,
    fbo: gl.GLuint,
    color_tex: gl.GLuint,

    fn init() !EglHeadless {
        var display = egl.eglGetPlatformDisplay(egl.EGL_PLATFORM_SURFACELESS_MESA, egl.EGL_DEFAULT_DISPLAY, null);
        if (display == egl.EGL_NO_DISPLAY) {
            display = egl.eglGetDisplay(egl.EGL_DEFAULT_DISPLAY);
        }
        if (display == egl.EGL_NO_DISPLAY) return error.EglNoDisplay;

        var major: egl.EGLint = 0;
        var minor: egl.EGLint = 0;
        if (egl.eglInitialize(display, &major, &minor) == egl.EGL_FALSE) return error.EglInitFailed;
        if (egl.eglBindAPI(egl.EGL_OPENGL_ES_API) == egl.EGL_FALSE) return error.EglBindApiFailed;

        const cfg_attribs = [_]egl.EGLint{
            egl.EGL_SURFACE_TYPE,    egl.EGL_PBUFFER_BIT,
            egl.EGL_RENDERABLE_TYPE, egl.EGL_OPENGL_ES3_BIT,
            egl.EGL_RED_SIZE,        8,
            egl.EGL_GREEN_SIZE,      8,
            egl.EGL_BLUE_SIZE,       8,
            egl.EGL_ALPHA_SIZE,      8,
            egl.EGL_NONE,
        };
        var config: egl.EGLConfig = null;
        var num_cfg: egl.EGLint = 0;
        if (egl.eglChooseConfig(display, &cfg_attribs, &config, 1, &num_cfg) == egl.EGL_FALSE or num_cfg < 1) {
            // Fallback without surface type requirement for surfaceless Mesa
            const sl_attribs = [_]egl.EGLint{
                egl.EGL_RENDERABLE_TYPE, egl.EGL_OPENGL_ES3_BIT,
                egl.EGL_RED_SIZE,        8,
                egl.EGL_GREEN_SIZE,      8,
                egl.EGL_BLUE_SIZE,       8,
                egl.EGL_ALPHA_SIZE,      8,
                egl.EGL_NONE,
            };
            if (egl.eglChooseConfig(display, &sl_attribs, &config, 1, &num_cfg) == egl.EGL_FALSE or num_cfg < 1) {
                return error.EglChooseConfigFailed;
            }
        }

        const pbuf_attribs = [_]egl.EGLint{
            egl.EGL_WIDTH,  16,
            egl.EGL_HEIGHT, 16,
            egl.EGL_NONE,
        };
        const surface = egl.eglCreatePbufferSurface(display, config, &pbuf_attribs);

        const ctx_attribs = [_]egl.EGLint{
            egl.EGL_CONTEXT_CLIENT_VERSION, 3,
            egl.EGL_NONE,
        };
        const context = egl.eglCreateContext(display, config, egl.EGL_NO_CONTEXT, &ctx_attribs);
        if (context == egl.EGL_NO_CONTEXT) return error.EglCreateContextFailed;

        if (egl.eglMakeCurrent(display, surface, surface, context) == egl.EGL_FALSE) {
            return error.EglMakeCurrentFailed;
        }

        // Create 1920x1080 RGBA8 offscreen FBO
        var color_tex: gl.GLuint = 0;
        gl.glGenTextures(1, &color_tex);
        gl.glBindTexture(gl.GL_TEXTURE_2D, color_tex);
        gl.glTexImage2D(gl.GL_TEXTURE_2D, 0, gl.GL_RGBA8, SIM_W, SIM_H, 0, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, null);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MIN_FILTER, gl.GL_LINEAR);
        gl.glTexParameteri(gl.GL_TEXTURE_2D, gl.GL_TEXTURE_MAG_FILTER, gl.GL_LINEAR);

        var fbo: gl.GLuint = 0;
        gl.glGenFramebuffers(1, &fbo);
        gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, fbo);
        gl.glFramebufferTexture2D(gl.GL_FRAMEBUFFER, gl.GL_COLOR_ATTACHMENT0, gl.GL_TEXTURE_2D, color_tex, 0);
        if (gl.glCheckFramebufferStatus(gl.GL_FRAMEBUFFER) != gl.GL_FRAMEBUFFER_COMPLETE) {
            return error.FboIncomplete;
        }

        return .{
            .display = display,
            .context = context,
            .surface = surface,
            .fbo = fbo,
            .color_tex = color_tex,
        };
    }

    fn deinit(self: *EglHeadless) void {
        gl.glDeleteFramebuffers(1, &self.fbo);
        gl.glDeleteTextures(1, &self.color_tex);
        _ = egl.eglMakeCurrent(self.display, egl.EGL_NO_SURFACE, egl.EGL_NO_SURFACE, egl.EGL_NO_CONTEXT);
        _ = egl.eglDestroyContext(self.display, self.context);
        if (self.surface != egl.EGL_NO_SURFACE) _ = egl.eglDestroySurface(self.display, self.surface);
        _ = egl.eglTerminate(self.display);
    }
};

fn capturePng(
    allocator: std.mem.Allocator,
    fbo: gl.GLuint,
    out_path: []const u8,
    composite_over_cinema_still: bool,
) !void {
    gl.glBindFramebuffer(gl.GL_FRAMEBUFFER, fbo);
    const total = @as(usize, @intCast(SIM_W)) * @as(usize, @intCast(SIM_H)) * 4;
    const raw = try allocator.alloc(u8, total);
    defer allocator.free(raw);
    const flipped = try allocator.alloc(u8, total);
    defer allocator.free(flipped);

    gl.glPixelStorei(gl.GL_PACK_ALIGNMENT, 1);
    gl.glReadPixels(0, 0, SIM_W, SIM_H, gl.GL_RGBA, gl.GL_UNSIGNED_BYTE, raw.ptr);

    const row_bytes: usize = @intCast(SIM_W * 4);
    for (0..@intCast(SIM_H)) |y| {
        const src_y = @as(usize, @intCast(SIM_H - 1)) - y;
        @memcpy(flipped[y * row_bytes .. (y + 1) * row_bytes], raw[src_y * row_bytes .. (src_y + 1) * row_bytes]);
    }

    if (composite_over_cinema_still) {
        // Verify zero-copy transparent center alpha before compositing!
        const center_off = (540 * @as(usize, @intCast(SIM_W)) + 960) * 4;
        const center_alpha = flipped[center_off + 3];
        std.debug.print("  [velvet-sim] Playback OSD center pixel alpha = {d} (expected 0 for zero-copy SurfaceView)\n", .{center_alpha});
        if (center_alpha != 0) return error.PlaybackOsdNotTransparent;

        // Composite engine's transparent OSD RGBA over a simulated 4K Dolby Vision cinema still
        const fw: f32 = @floatFromInt(SIM_W);
        const fh: f32 = @floatFromInt(SIM_H);
        for (0..@intCast(SIM_H)) |yi| {
            const v = @as(f32, @floatFromInt(yi)) / fh;
            for (0..@intCast(SIM_W)) |xi| {
                const u = @as(f32, @floatFromInt(xi)) / fw;
                // Simulated warm desert dusk anamorphic cinema frame (2.39:1 letterboxed)
                var bg_r: f32 = 0.015;
                var bg_g: f32 = 0.014;
                var bg_b: f32 = 0.022;
                if (v > 0.11 and v < 0.89) {
                    const dx = (u - 0.64) * 1.77;
                    const dy = v - 0.44;
                    const d = @sqrt(dx * dx + dy * dy);
                    const sun = @exp(-d * 2.4) * 0.85 + @exp(-d * 7.5) * 0.55;
                    const horizon = @exp(-@abs(v - 0.56) * 8.0) * 0.35;
                    bg_r = 0.08 + sun * 0.92 + horizon * 0.68;
                    bg_g = 0.06 + sun * 0.52 + horizon * 0.34;
                    bg_b = 0.11 + sun * 0.24 + (1.0 - v) * 0.14;
                    // Distant dune silhouettes
                    const dune = 0.60 + 0.045 * @sin(u * 6.2) + 0.02 * @cos(u * 14.0);
                    if (v > dune) {
                        bg_r *= 0.30;
                        bg_g *= 0.26;
                        bg_b *= 0.30;
                    }
                    // Subtle filmic tone curve
                    bg_r = bg_r / (1.0 + bg_r * 0.55);
                    bg_g = bg_g / (1.0 + bg_g * 0.55);
                    bg_b = bg_b / (1.0 + bg_b * 0.55);
                }

                const off = (yi * @as(usize, @intCast(SIM_W)) + xi) * 4;
                const a = @as(f32, @floatFromInt(flipped[off + 3])) / 255.0;
                const fg_r = @as(f32, @floatFromInt(flipped[off + 0])) / 255.0;
                const fg_g = @as(f32, @floatFromInt(flipped[off + 1])) / 255.0;
                const fg_b = @as(f32, @floatFromInt(flipped[off + 2])) / 255.0;

                const out_r = fg_r * a + bg_r * (1.0 - a);
                const out_g = fg_g * a + bg_g * (1.0 - a);
                const out_b = fg_b * a + bg_b * (1.0 - a);

                flipped[off + 0] = @intFromFloat(std.math.clamp(out_r * 255.0, 0.0, 255.0));
                flipped[off + 1] = @intFromFloat(std.math.clamp(out_g * 255.0, 0.0, 255.0));
                flipped[off + 2] = @intFromFloat(std.math.clamp(out_b * 255.0, 0.0, 255.0));
                flipped[off + 3] = 255;
            }
        }
    }

    const zpath = try allocator.dupeZ(u8, out_path);
    defer allocator.free(zpath);
    const ok = stbiw.stbi_write_png(zpath.ptr, SIM_W, SIM_H, 4, flipped.ptr, SIM_W * 4);
    if (ok == 0) return error.PngWriteFailed;
}

fn resolveMediaDir(allocator: std.mem.Allocator) ![]u8 {
    // Support invoking from either repo root or client-tv/engine
    if (std.fs.cwd().access(".local-design", .{})) |_| {
        try std.fs.cwd().makePath(".local-design/design/velvet/media");
        return try allocator.dupe(u8, ".local-design/design/velvet/media");
    } else |_| {}
    try std.fs.cwd().makePath("../../.local-design/design/velvet/media");
    return try allocator.dupe(u8, "../../.local-design/design/velvet/media");
}

pub fn main() !void {
    const allocator = std.heap.c_allocator;
    const media_dir = try resolveMediaDir(allocator);
    defer allocator.free(media_dir);

    var headless = try EglHeadless.init();
    defer headless.deinit();

    const renderer_str = gl.glGetString(gl.GL_RENDERER);
    if (renderer_str != null) {
        std.debug.print("[velvet-sim] Headless EGL + GLES 3.2 ready: {s}\n", .{std.mem.span(renderer_str)});
    }

    const eng = try engine_mod.VelvetEngine.init(allocator, SIM_W, SIM_H);
    defer eng.deinit();

    // Deterministic living-room wall clock (2:27 AM -> 175m movie ends at 5:22 AM)
    eng.state.clock.setFixed(2, 27);
    eng.setHomeJson(SIM_HOME_JSON);

    // 1. Capture `home-continue.png` (Continue Watching 3-col 16:9 landscape wall)
    for (0..30) |_| eng.frame(1.0 / 60.0);
    {
        const p = try std.fmt.allocPrint(allocator, "{s}/home-continue.png", .{media_dir});
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
        std.debug.print("[velvet-sim] Wrote {s}\n", .{p});
    }

    // 2. Navigate to Browse / FlixInfo mode (`Movies -> Trending`) & capture `home-movies-focus.png`
    eng.onDpad(@intFromEnum(core.DpadAction.up)); // focus top_tabs
    eng.onDpad(@intFromEnum(core.DpadAction.right)); // Trending
    eng.onDpad(@intFromEnum(core.DpadAction.down)); // enter 6-col poster grid on "You Can See Everything"
    for (0..36) |_| eng.frame(1.0 / 60.0); // settle spring + 0.6s trailer dwell bar fill
    {
        const p = try std.fmt.allocPrint(allocator, "{s}/home-movies-focus.png", .{media_dir});
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
        std.debug.print("[velvet-sim] Wrote {s}\n", .{p});
    }

    // 3. Motion sequence (`motion-focus-00.png` .. `motion-focus-15.png`):
    //    - 00..05: Spring focus + warm-amber -> crimson-ruby adaptive glow crossfade (Right to "The Odyssey")
    //    - 06..11: Mid-flight D-pad interruption -> Right to cool cyan-sapphire "Heart of the Beast"
    //    - 12..15: Reduced-motion mode snap (Right to violet "Wicker" -> instant scale snap + 80ms fade)
    eng.onDpad(@intFromEnum(core.DpadAction.right)); // -> card 1 (crimson-ruby)
    for (0..6) |fi| {
        eng.frame(1.0 / 30.0);
        const p = try std.fmt.allocPrint(allocator, "{s}/motion-focus-{d:0>2}.png", .{ media_dir, fi });
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
    }

    // Interrupt mid-motion! Move right immediately to card 2 (cyan-sapphire)
    eng.onDpad(@intFromEnum(core.DpadAction.right));
    for (6..12) |fi| {
        eng.frame(1.0 / 30.0);
        const p = try std.fmt.allocPrint(allocator, "{s}/motion-focus-{d:0>2}.png", .{ media_dir, fi });
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
    }

    // Enable reduced motion & move right to card 3 (violet) -> instant focus scale snap
    eng.state.setReducedMotion(true);
    eng.onDpad(@intFromEnum(core.DpadAction.right));
    for (12..16) |fi| {
        eng.frame(1.0 / 30.0);
        const p = try std.fmt.allocPrint(allocator, "{s}/motion-focus-{d:0>2}.png", .{ media_dir, fi });
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
    }
    eng.state.setReducedMotion(false);
    std.debug.print("[velvet-sim] Wrote motion-focus-00.png .. motion-focus-15.png\n", .{});

    // Return focus to card 0 ("You Can See Everything") for Source Picker capture
    eng.onDpad(@intFromEnum(core.DpadAction.left));
    eng.onDpad(@intFromEnum(core.DpadAction.left));
    eng.onDpad(@intFromEnum(core.DpadAction.left));
    for (0..25) |_| eng.frame(1.0 / 60.0);

    // 4. Open Source Picker (`LongSelect`) + feed Goose-ranked streams -> `source-picker.png`
    eng.onDpad(@intFromEnum(core.DpadAction.long_select));
    eng.setStreamsJson(SIM_STREAMS_JSON);
    for (0..25) |_| eng.frame(1.0 / 60.0);
    {
        const p = try std.fmt.allocPrint(allocator, "{s}/source-picker.png", .{media_dir});
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, false);
        std.debug.print("[velvet-sim] Wrote {s}\n", .{p});
    }

    // 5. Select stream & enter Transparent Playback OSD -> `playback-osd.png`
    eng.onDpad(@intFromEnum(core.DpadAction.select));
    eng.setPlaybackState(
        true,
        false,
        3420.0, // 57:00 elapsed
        9840.0, // 2:44:00 total
        "The Odyssey",
        "4K · DV · HDR10 · HEVC · AC-3 5.1 · OPTICAL NATIVE",
    );
    for (0..20) |_| eng.frame(1.0 / 60.0);
    {
        const p = try std.fmt.allocPrint(allocator, "{s}/playback-osd.png", .{media_dir});
        defer allocator.free(p);
        try capturePng(allocator, headless.fbo, p, true);
        std.debug.print("[velvet-sim] Wrote {s}\n", .{p});
    }

    std.debug.print("[velvet-sim] All 20 visual captures rendered successfully!\n", .{});
}
