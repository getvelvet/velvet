//! `velvet-sim --real-art <dir>`: drives the real engine with live Velvet Brain JSON fixtures and decoded
//! TMDb artwork (`rgba_manifest.tsv`), serving every `load_art` / `load_feed` / `load_series` /
//! `fetch_streams` / `search` / `play_*` command the engine emits, then captures 1920x1080 PNGs.
const std = @import("std");
const engine_mod = @import("engine.zig");
const core = @import("../core/core.zig");
const sim = @import("sim.zig");
const gl = @import("kiln").gfx.gl.c;

const ArtFile = struct { path: []const u8, w: i32, h: i32 };

const REAL_STREAMS_JSON =
    \\{"elapsed_ms":312,"candidates":[
    \\ {"id":"rs-1","provider":"torrentio","debrid_provider":"RD","raw_title":"Constantine.2005.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.Atmos.7.1-FraMeSToR.mkv","direct_url":"velvet-stream:rs-1","size_bytes":61400000000,"seeders":214,"cached":true,"parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"TRUEHD","channels":"7.1","is_remux":true,"is_webdl":false,"is_cam":false},"score":980,"optical_badge":"optical_heavy"},
    \\ {"id":"rs-2","provider":"comet","debrid_provider":"RD","raw_title":"Constantine.2005.2160p.WEB-DL.DV.HDR10.HEVC.DD5.1-FLUX.mkv","direct_url":"velvet-stream:rs-2","size_bytes":18900000000,"seeders":412,"cached":true,"parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"AC3","channels":"5.1","is_remux":false,"is_webdl":true,"is_cam":false},"score":962,"optical_badge":"optical_native"},
    \\ {"id":"rs-3","provider":"torrentio","debrid_provider":"PM","raw_title":"Constantine.2005.2160p.UHD.BluRay.HDR10.AV1.DTS-HD.MA.5.1-NOIR.mkv","direct_url":"velvet-stream:rs-3","size_bytes":24100000000,"seeders":188,"cached":true,"parsed":{"resolution":2160,"codec":"AV1","hdr":"HDR10","audio":"DTS","channels":"5.1","is_remux":false,"is_webdl":false,"is_cam":false},"score":901,"optical_badge":"optical_downmix"},
    \\ {"id":"rs-4","provider":"torz","debrid_provider":"RD","raw_title":"Constantine.2005.1080p.BluRay.x264.AC3.5.1-SPARKS.mkv","direct_url":"velvet-stream:rs-4","size_bytes":9800000000,"seeders":640,"cached":true,"parsed":{"resolution":1080,"codec":"H264","hdr":"SDR","audio":"AC3","channels":"5.1","is_remux":false,"is_webdl":false,"is_cam":false},"score":812,"optical_badge":"optical_native"},
    \\ {"id":"rs-5","provider":"comet","raw_title":"Constantine.2005.1080p.WEBRip.x265.AAC.2.0-RARBG.mkv","direct_url":"velvet-stream:rs-5","size_bytes":2100000000,"seeders":96,"cached":false,"parsed":{"resolution":1080,"codec":"HEVC","hdr":"SDR","audio":"AAC","channels":"2.0","is_remux":false,"is_webdl":false,"is_cam":false},"score":640,"optical_badge":"unknown"}
    \\]}
;

/// Phone-remote search carrying accented Latin titles (no artwork: the serif fallback titles render).
const UNICODE_SEARCH_RAIL =
    \\{"id":"search","section":"search","title":"Search: Shō","card_style":"poster","items":[
    \\ {"id":"series:126308","kind":"series","title":"Shōgun","year":2024,"palette":{"focus_rgb":[196,120,70],"ambient_rgb":[40,22,12]}},
    \\ {"id":"movie:194","kind":"movie","title":"Amélie","year":2001,"palette":{"focus_rgb":[200,80,60],"ambient_rgb":[44,16,10]}},
    \\ {"id":"movie:447404","kind":"movie","title":"Pokémon Detective Pikachu","year":2019,"palette":{"focus_rgb":[220,180,60],"ambient_rgb":[40,32,10]}},
    \\ {"id":"movie:101","kind":"movie","title":"Léon: The Professional","year":1994,"palette":{"focus_rgb":[150,140,120],"ambient_rgb":[26,24,20]}},
    \\ {"id":"anime:9001","kind":"anime","title":"Ōkami Kodomo no Ame to Yuki","year":2012,"palette":{"focus_rgb":[120,160,190],"ambient_rgb":[16,24,30]}},
    \\ {"id":"movie:1391","kind":"movie","title":"Y Tu Mamá También","year":2001,"palette":{"focus_rgb":[210,170,90],"ambient_rgb":[38,30,14]}},
    \\ {"id":"movie:8202","kind":"movie","title":"Æon Flux","year":2005,"palette":{"focus_rgb":[110,170,140],"ambient_rgb":[14,28,22]}},
    \\ {"id":"movie:62","kind":"movie","title":"Łódź — Città Aperta","year":1946,"palette":{"focus_rgb":[160,150,140],"ambient_rgb":[24,22,20]}},
    \\ {"id":"movie:7345","kind":"movie","title":"Žižek’s Guide… “Cinema”","year":2006,"palette":{"focus_rgb":[180,90,90],"ambient_rgb":[30,14,14]}},
    \\ {"id":"movie:11216","kind":"movie","title":"Cinéma Paradiso","year":1988,"palette":{"focus_rgb":[200,150,100],"ambient_rgb":[36,26,16]}}
    \\]}
;

const Harness = struct {
    allocator: std.mem.Allocator,
    io: std.Io,
    eng: *engine_mod.VelvetEngine,
    fbo: gl.GLuint,
    media_dir: []const u8,
    manifest: std.StringHashMap(ArtFile),
    home_json: []u8,
    discovery_json: []u8,
    series_json: []u8,
    season_json: []u8,
    feed_json: []u8,
    uploads: usize = 0,
    misses: usize = 0,
    count: usize = 0,

    fn dpad(self: *Harness, a: core.DpadAction) void {
        self.eng.onDpad(@backingInt(a));
        self.serve();
    }

    /// Runs frames, serving host commands after each (art uploads land on the next frame).
    fn settle(self: *Harness, frames: usize) void {
        for (0..frames) |_| {
            self.eng.frame(1.0 / 60.0);
            self.serve();
        }
    }

    fn shot(self: *Harness, name: []const u8, mode: sim.Composite) !void {
        const p = try std.fmt.allocPrint(self.allocator, "{s}/{s}", .{ self.media_dir, name });
        defer self.allocator.free(p);
        try sim.capturePng(self.allocator, self.fbo, p, mode, null);
        self.count += 1;
        std.debug.print("[velvet-sim:real-art] Wrote {s}\n", .{p});
    }

    fn uploadArt(self: *Harness, key: []const u8) void {
        const art = self.manifest.get(key) orelse {
            self.misses += 1;
            return;
        };
        const bytes = std.Io.Dir.cwd().readFileAlloc(self.io, art.path, self.allocator, .limited(64 * 1024 * 1024)) catch {
            self.misses += 1;
            return;
        };
        defer self.allocator.free(bytes);
        self.eng.uploadTextureRgba(key, art.w, art.h, bytes);
        self.uploads += 1;
    }

    fn loadPixels(self: *Harness, key: []const u8) ?sim.ImageBg {
        const art = self.manifest.get(key) orelse return null;
        const bytes = std.Io.Dir.cwd().readFileAlloc(self.io, art.path, self.allocator, .limited(64 * 1024 * 1024)) catch return null;
        return .{ .pixels = bytes, .w = @intCast(art.w), .h = @intCast(art.h), .rect = .{ 0, 0, 1920, 1080 } };
    }

    /// Drains and answers every queued engine command like the Android shell would.
    fn serve(self: *Harness) void {
        while (self.eng.pollCommand()) |cmd| {
            defer self.allocator.free(cmd);
            self.handle(cmd) catch |err| std.debug.print("[velvet-sim:real-art] command failed ({}): {s}\n", .{ err, cmd });
        }
    }

    fn handle(self: *Harness, cmd: []const u8) !void {
        var parsed = try std.json.parseFromSlice(std.json.Value, self.allocator, cmd, .{});
        defer parsed.deinit();
        const o = parsed.value.object;
        const name = o.get("cmd").?.string;
        if (std.mem.eql(u8, name, "load_art")) {
            self.uploadArt(o.get("key").?.string);
        } else if (std.mem.eql(u8, name, "load_feed")) {
            const feed = o.get("feed").?.string;
            const page = o.get("page").?.integer;
            const append = o.get("append").?.bool;
            if (page > 1) return; // single-page fixtures
            const body = try self.feedFor(feed);
            defer self.allocator.free(body);
            self.eng.setFeedJson(body, append);
        } else if (std.mem.eql(u8, name, "load_series")) {
            self.eng.setSeriesJson(self.series_json);
        } else if (std.mem.eql(u8, name, "load_season")) {
            if (o.get("season").?.integer == 1) self.eng.setSeriesJson(self.season_json);
        } else if (std.mem.eql(u8, name, "fetch_streams")) {
            self.eng.setStreamsJson(REAL_STREAMS_JSON);
        } else if (std.mem.eql(u8, name, "play_trailer")) {
            self.eng.setPlaybackState(false, false, 48.0, 127.0, "", "TRAILER");
        } else if (std.mem.eql(u8, name, "play_stream")) {
            const title = if (o.get("title")) |t| t.string else "Now Playing";
            self.eng.setPlaybackState(true, false, 1860.0, 7260.0, title, "4K  ·  Dolby Vision  ·  HEVC  ·  AC-3 5.1  ·  Optical native");
        } else if (std.mem.eql(u8, name, "search")) {
            const q = o.get("query").?.string;
            const body = try self.searchHome(q, null);
            defer self.allocator.free(body);
            self.eng.setHomeJson(body);
        }
    }

    /// trending_movies is real; every other feed key is synthesised from the real items (rotated).
    fn feedFor(self: *Harness, key: []const u8) ![]u8 {
        var arena = std.heap.ArenaAllocator.init(self.allocator);
        defer arena.deinit();
        const a = arena.allocator();
        var v = try std.json.parseFromSliceLeaky(std.json.Value, a, self.feed_json, .{});
        if (!std.mem.eql(u8, key, "trending_movies")) {
            try v.object.put(a, "feed", .{ .string = key });
            try v.object.put(a, "has_more", .{ .bool = false });
            const items = &v.object.getPtr("items").?.array;
            const rot = core.state.hashSeed(key) % @as(u32, @intCast(@max(items.items.len, 1)));
            std.mem.rotate(std.json.Value, items.items, rot);
        }
        return std.json.Stringify.valueAlloc(self.allocator, v, .{});
    }

    /// Home snapshot with a lead "search" rail: real items whose title contains `q` (or a custom rail).
    fn searchHome(self: *Harness, q: []const u8, custom_rail: ?[]const u8) ![]u8 {
        var arena = std.heap.ArenaAllocator.init(self.allocator);
        defer arena.deinit();
        const a = arena.allocator();
        var home = try std.json.parseFromSliceLeaky(std.json.Value, a, self.home_json, .{});
        const rails = &home.object.getPtr("rails").?.array;
        var search_rail: std.json.Value = undefined;
        if (custom_rail) |cr| {
            search_rail = try std.json.parseFromSliceLeaky(std.json.Value, a, cr, .{});
        } else {
            var items = std.json.Array.init(a);
            var seen = std.StringHashMap(void).init(a);
            const needle = try std.ascii.allocLowerString(a, std.mem.trim(u8, q, " "));
            for (rails.items) |rail| {
                for (rail.object.get("items").?.array.items) |it| {
                    const title = it.object.get("title").?.string;
                    const id = it.object.get("id").?.string;
                    const lower = try std.ascii.allocLowerString(a, title);
                    if (needle.len == 0 or std.mem.find(u8, lower, needle) == null) continue;
                    if (seen.contains(id)) continue;
                    try seen.put(id, {});
                    try items.append(it);
                }
            }
            var obj: std.json.ObjectMap = .empty;
            try obj.put(a, "id", .{ .string = "search" });
            try obj.put(a, "section", .{ .string = "search" });
            try obj.put(a, "title", .{ .string = try std.fmt.allocPrint(a, "Search: {s}", .{q}) });
            try obj.put(a, "card_style", .{ .string = "poster" });
            try obj.put(a, "items", .{ .array = items });
            search_rail = .{ .object = obj };
        }
        try rails.insert(0, search_rail);
        return std.json.Stringify.valueAlloc(self.allocator, home, .{});
    }

    /// Types one keyboard character by walking the D-pad focus across the 6x6 grid.
    fn typeChar(self: *Harness, ch: u8) void {
        const keys = core.state.KEYBOARD_KEYS;
        const target = std.mem.findScalar(u8, keys, std.ascii.toUpper(ch)) orelse return;
        const cols = core.state.KEYBOARD_COLS;
        while (true) {
            const cur = self.eng.state.search_key_idx;
            if (cur >= core.state.KEYBOARD_GRID_KEYS) {
                self.dpad(.up);
                continue;
            }
            const cr = cur / cols;
            const cc = cur % cols;
            const tr = target / cols;
            const tc = target % cols;
            if (cr < tr) self.dpad(.down) else if (cr > tr) self.dpad(.up) else if (cc < tc) self.dpad(.right) else if (cc > tc) self.dpad(.left) else break;
        }
        self.dpad(.select);
    }

    fn openDrawerTo(self: *Harness, section_idx: usize) void {
        var guard: usize = 0;
        while (self.eng.state.focus_zone != .drawer and guard < 16) : (guard += 1) self.dpad(.left);
        while (self.eng.state.drawer_idx > section_idx) self.dpad(.up);
        while (self.eng.state.drawer_idx < section_idx) self.dpad(.down);
        self.dpad(.select);
    }

    fn gotoTab(self: *Harness, tab: core.FilterTab) void {
        var guard: usize = 0;
        while (self.eng.state.focus_zone != .top_tabs and guard < 16) : (guard += 1) self.dpad(.up);
        while (@backingInt(self.eng.state.tab) > @backingInt(tab)) self.dpad(.left);
        while (@backingInt(self.eng.state.tab) < @backingInt(tab)) self.dpad(.right);
    }
};

fn readAll(allocator: std.mem.Allocator, io: std.Io, dir: []const u8, name: []const u8) ![]u8 {
    const p = try std.fs.path.join(allocator, &.{ dir, name });
    defer allocator.free(p);
    return std.Io.Dir.cwd().readFileAlloc(io, p, allocator, .limited(32 * 1024 * 1024));
}

pub fn run(allocator: std.mem.Allocator, io: std.Io, dir: []const u8, media_dir: []const u8) !void {
    var headless = try sim.EglHeadless.init(.{ .width = sim.SIM_W, .height = sim.SIM_H });
    defer headless.deinit();
    if (gl.glGetString(gl.GL_RENDERER)) |r| std.debug.print("[velvet-sim:real-art] Headless EGL + GLES ready: {s}\n", .{std.mem.span(r)});

    // ---- Fixtures
    const manifest_text = try readAll(allocator, io, dir, "rgba_manifest.tsv");
    defer allocator.free(manifest_text);
    var manifest = std.StringHashMap(ArtFile).init(allocator);
    defer manifest.deinit();
    var lines = std.mem.tokenizeScalar(u8, manifest_text, '\n');
    while (lines.next()) |line| {
        var cols = std.mem.splitScalar(u8, std.mem.trimEnd(u8, line, "\r"), '\t');
        const key = cols.next() orelse continue;
        const path = cols.next() orelse continue;
        const w = std.fmt.parseInt(i32, cols.next() orelse continue, 10) catch continue;
        const h = std.fmt.parseInt(i32, cols.next() orelse continue, 10) catch continue;
        try manifest.put(key, .{ .path = path, .w = w, .h = h });
    }

    const t0 = core.clock.monotonicNs();
    const eng = try engine_mod.VelvetEngine.init(allocator, sim.SIM_W, sim.SIM_H);
    defer eng.deinit();
    std.debug.print("[velvet-sim:real-art] Engine init {d} ms; atlas rows {d}/2048, dropped glyphs {d}; manifest {d} images\n", .{ (core.clock.monotonicNs() -| t0) / std.time.ns_per_ms, eng.renderer.text_atlas.used_rows, eng.renderer.text_atlas.overflow_glyphs, manifest.count() });

    var h = Harness{
        .allocator = allocator,
        .io = io,
        .eng = eng,
        .fbo = headless.fbo,
        .media_dir = media_dir,
        .manifest = manifest,
        .home_json = try readAll(allocator, io, dir, "home.json"),
        .discovery_json = try readAll(allocator, io, dir, "discovery.json"),
        .series_json = try readAll(allocator, io, dir, "series-105248.json"),
        .season_json = try readAll(allocator, io, dir, "season-105248-1.json"),
        .feed_json = try readAll(allocator, io, dir, "feed-trending-movies.json"),
    };
    defer {
        allocator.free(h.home_json);
        allocator.free(h.discovery_json);
        allocator.free(h.series_json);
        allocator.free(h.season_json);
        allocator.free(h.feed_json);
    }

    eng.state.clock.setFixed(21, 42);
    eng.setDiscoveryJson(h.discovery_json);
    eng.setHomeJson(h.home_json);
    h.settle(90);

    // 04. Continue Watching (landscape stills, inset progress pills, lighter scrim)
    h.dpad(.right);
    h.settle(60);
    try h.shot("v2-real-04-continue.png", .none);

    // 01. Browse: Movies -> Trending (real feed), first poster focused (Clearlogo + backdrop)
    h.gotoTab(.trending);
    h.dpad(.down);
    h.settle(90);
    try h.shot("v2-real-01-browse.png", .none);

    // 02. Smoked-glass drawer over real Browse art
    h.dpad(.left);
    h.settle(40);
    try h.shot("v2-real-02-drawer.png", .none);
    h.dpad(.right);
    h.settle(20);

    // 03. Genres: serif strip -> Sci-Fi, then into the wall
    h.gotoTab(.genres);
    h.dpad(.down); // strip
    h.dpad(.right);
    h.dpad(.right); // Sci-Fi
    h.settle(10);
    h.dpad(.down); // grid
    h.dpad(.right);
    h.settle(90);
    try h.shot("v2-real-03-genres.png", .none);

    // 05. Episodes: TV Shows -> Continue Watching -> hold OK on Cyberpunk: Edgerunners -> Episodes
    h.dpad(.left);
    h.openDrawerTo(1);
    h.settle(10);
    h.gotoTab(.continue_watching);
    h.dpad(.down);
    h.settle(20);
    h.dpad(.long_select);
    h.settle(10);
    {
        var abuf: [7]core.types.DetailAction = undefined;
        const acts = eng.state.detailActions(&abuf);
        var target: usize = 0;
        for (acts, 0..) |a, i| if (a == .episodes) {
            target = i;
        };
        for (0..target / 2) |_| h.dpad(.down);
        if (target % 2 == 1) h.dpad(.right);
    }
    h.dpad(.select);
    h.settle(40);
    h.dpad(.down);
    h.dpad(.down);
    h.settle(90);
    try h.shot("v2-real-05-episodes.png", .none);
    h.dpad(.back); // -> detail
    h.settle(10);
    h.dpad(.back); // -> browse
    h.settle(10);

    // 06. Detail + 16:9 trailer stage: Movies -> Continue Watching -> hold OK on Constantine
    h.dpad(.left);
    h.openDrawerTo(0);
    h.settle(10);
    h.gotoTab(.continue_watching);
    h.dpad(.down);
    h.dpad(.right); // Constantine
    h.settle(20);
    h.dpad(.long_select);
    h.settle(30);
    h.dpad(.right); // focus "Choose Source": the ivory fill follows focus
    h.settle(40);
    const detail_item = eng.state.detail_item.?;
    const still_key = detail_item.backdrop_path orelse detail_item.landscape_path orelse "";
    var still = h.loadPixels(still_key);
    defer if (still) |st| allocator.free(st.pixels);
    if (still) |*st| {
        const r = core.state.TRAILER_STAGE_RECT;
        st.rect = .{ r[0], r[1], r[2], r[3] };
        try h.shot("v2-real-06-detail-trailer.png", .{ .image = st.* });
    } else {
        try h.shot("v2-real-06-detail-trailer.png", .cinema_still);
    }

    // 08. Source Picker (Choose Source)
    h.dpad(.select);
    h.settle(10);
    h.dpad(.down);
    h.settle(40);
    try h.shot("v2-real-08-sources.png", .none);

    // 09. Playback OSD over the real backdrop (stream chosen -> shell reports playback; Down focuses Pause pill)
    h.dpad(.select);
    h.settle(20);
    h.dpad(.down);
    h.settle(20);
    if (still) |*st| {
        st.rect = .{ 0, 0, 1920, 1080 };
        try h.shot("v2-real-09-osd.png", .{ .image = st.* });
    } else {
        try h.shot("v2-real-09-osd.png", .cinema_still);
    }
    eng.setPlaybackState(false, false, 0, 0, "", "");
    h.settle(10);
    h.dpad(.back); // close detail
    h.settle(10);

    // 07. Search: drawer -> Search, type "THE" on the 6x6 keyboard, live real results (5 columns)
    h.dpad(.left);
    h.openDrawerTo(3);
    h.settle(10);
    h.typeChar('t');
    h.typeChar('h');
    h.typeChar('e');
    h.dpad(.right);
    h.settle(90);
    try h.shot("v2-real-07-search.png", .none);

    // 10. Unicode: a phone-remote query "Shō" with accented titles (serif fallback cards)
    {
        const body = try h.searchHome("", UNICODE_SEARCH_RAIL);
        defer allocator.free(body);
        eng.setHomeJson(body);
    }
    h.settle(60);
    try h.shot("v2-real-10-unicode.png", .none);

    std.debug.print("[velvet-sim:real-art] {d} captures; {d} real textures uploaded, {d} keys not in fixture pack\n", .{ h.count, h.uploads, h.misses });
}
