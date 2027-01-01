import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { es5Violations } from "../../web-shell/tests/es5.mjs";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const shellDir = path.resolve(__dirname, "../../web-shell");
const repoRoot = path.resolve(shellDir, "../..");

function readWasm(wasmName) {
  for (const candidate of [
    path.join(shellDir, "wasm", wasmName),
    path.join(repoRoot, "client-tv/engine/zig-out/web", wasmName),
  ]) {
    if (fs.existsSync(candidate)) return fs.readFileSync(candidate);
  }
  throw new Error(`Missing ${wasmName}. Build it first with: (cd client-tv/engine && zig build wasm)`);
}

const ABI = require(path.join(shellDir, "js/abi_layout.js"));
const { CoreHost } = require(path.join(shellDir, "js/core-host.js"));
const { CaptionsEngine, parseWebVtt, mergeCoveredRanges, activeCuesAt } = require(path.join(shellDir, "js/captions.js"));
const {
  normalizeBaseUrl,
  isSafeHttpUrl,
  buildStreamResolvePayload,
  mergeDiscoveryPayloads,
  composeSearchHomeSnapshot,
  adaptWorkDetailToSeries,
} = require(path.join(shellDir, "js/brain.js"));

for (const wasmName of ["velvet_core.wasm", "velvet_core_simd.wasm"]) {
  test(`Wasm32 core (${wasmName}) instantiates, replays contract home/series/streams, and enforces pointer rules`, async () => {
    const bytes = readWasm(wasmName);
    const host = new CoreHost(ABI, {
      nowUnix: () => 1764806400, // fixed deterministic epoch
      utcOffsetSecs: () => -28800,
    });
    await host.loadFromBytes(bytes, 0);

    const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
    const streamsJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/streams.json"), "utf8");
    assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);

    let status = host.tick(0.016);
    assert.ok((status & 16) !== 0, "home feed should bump region revisions");
    const dirty = host.dirtyRegionMask();
    assert.ok((dirty & (1 << ABI.Region.browse)) !== 0);
    const snap = host.readSnapshot(dirty);
    assert.ok(snap.browse && snap.browse.tabs.length === 6);
    assert.ok(snap.chrome && snap.chrome.clock.length > 0);

    // Feed a 3-item Trending Movies rail on top of the contract snapshot and enter grid
    const multiHome = JSON.parse(homeJson);
    multiHome.rails.push({
      id: "movies_trending_multi",
      section: "movies",
      title: "Trending Movies",
      card_style: "poster",
      items: [
        { id: "movie:10", title: "Dune", kind: "movie", year: 2021, runtime_mins: 155 },
        { id: "movie:20", title: "Arrival", kind: "movie", year: 2016, runtime_mins: 116 },
        { id: "movie:30", title: "Blade Runner 2049", kind: "movie", year: 2017, runtime_mins: 164 },
      ],
    });
    assert.equal(host.feed(ABI.FeedKind.home, JSON.stringify(multiHome), 0), 0);
    // Navigate to top_tabs -> Trending -> content_grid
    if (host.u32("focus_zone") === ABI.FocusZone.content_grid) {
      host.dpad(ABI.DpadAction.up, false);
    }
    host.dpad(ABI.DpadAction.right, false);
    host.dpad(ABI.DpadAction.down, false);
    host.tick(0.016);
    assert.equal(host.u32("focus_zone"), ABI.FocusZone.content_grid);
    const gridCount = host.u32("grid_count");
    assert.ok(gridCount >= 2, `expected >=2 items in grid, got ${gridCount}`);

    // Pointer hover moves focus silently (nav sound remains 0)
    host.pollNavSound();
    assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, 1), true);
    host.tick(0.016);
    assert.equal(host.u32("focused_index"), 1);
    assert.equal(host.pollNavSound(), 0, "pointer hover must stay silent");

    // Out-of-bounds hover is rejected cleanly
    assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, 9999), false);
    assert.equal(host.u32("focused_index"), 1);

    // Hold OK opens Detail screen cleanly
    host.dpad(ABI.DpadAction.long_select, false);
    host.tick(0.016);
    assert.equal(host.u32("screen_mode"), ABI.ScreenMode.detail);
    const detSnap = host.readSnapshot(1 << ABI.Region.detail);
    assert.ok(detSnap.detail && detSnap.detail.item && detSnap.detail.actions.length >= 1);

    // Streams payload feeds cleanly without panic
    assert.equal(host.feed(ABI.FeedKind.streams, streamsJson, 0), 0);
    host.tick(0.016);
  });
}

test("Wasm32 core mirrors GET /api/v1/system/update into Settings › About, quiet unless newer", async () => {
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 0);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  assert.equal(ABI.FeedKind.brain_update, 20);

  // Drawer -> Settings (drawer row 5).
  host.dpad(ABI.DpadAction.left, false);
  for (let i = 0; i < 5; i++) host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  host.tick(0.016);
  assert.equal(host.u32("section"), ABI.Section.settings);
  const settings = () => host.readSnapshot(1 << ABI.Region.settings).settings;
  assert.deepEqual(settings().brain_update, { current: null, latest: null });

  const pending = { current_version: "0.2.0", update_available: false, status: "pending", enabled: true, install_kind: "tarball" };
  assert.equal(host.feed(ABI.FeedKind.brain_update, JSON.stringify(pending), 0), 0);
  host.tick(0.016);
  assert.deepEqual(settings().brain_update, { current: "0.2.0", latest: null });

  const available = {
    current_version: "0.2.0", latest_version: "9.9.0", update_available: true, status: "ok",
    release_url: "https://github.com/getvelvet/velvet/releases/tag/v9.9.0", enabled: true, install_kind: "tarball",
  };
  assert.equal(host.feed(ABI.FeedKind.brain_update, JSON.stringify(available), 0), 0);
  host.tick(0.016);
  assert.ok((host.dirtyRegionMask() & (1 << ABI.Region.settings)) !== 0, "update must dirty the settings region");
  assert.deepEqual(settings().brain_update, { current: "0.2.0", latest: "9.9.0" });

  // Failures (offline/404 -> empty body) and malformed bodies clear silently, never error.
  assert.equal(host.feed(ABI.FeedKind.brain_update, "{not json", 0), 0);
  host.tick(0.016);
  assert.deepEqual(settings().brain_update, { current: null, latest: null });
  assert.equal(host.feed(ABI.FeedKind.brain_update, JSON.stringify(available), 0), 0);
  assert.equal(host.feed(ABI.FeedKind.brain_update, "", 0), 0);
  host.tick(0.016);
  assert.deepEqual(settings().brain_update, { current: null, latest: null });
});

test("CaptionsEngine honors auto_subtitle=0, explicit Off, overlapping top+bottom signs, and rejects stale replies", async () => {
  const vttWin0 = [
    "WEBVTT",
    "NOTE velvet from=0.000 until=60.000 complete=0",
    "",
    "00:00:02.000 --> 00:00:08.000 line:6%",
    "Sign: Shibuya Station",
    "",
    "00:00:04.000 --> 00:00:06.000",
    "<i>Domain Expansion!</i>",
  ].join("\n");

  const parsed = parseWebVtt(vttWin0);
  assert.deepEqual(parsed.meta, { from: 0, until: 60, complete: false });
  assert.equal(parsed.cues.length, 2);
  assert.equal(parsed.cues[0].top, true);
  assert.equal(parsed.cues[1].top, false);

  // Overlapping long sign + short dialogue both active at t=5.0
  const active = activeCuesAt(parsed.cues, 5.0);
  assert.equal(active.length, 2);
  assert.deepEqual(mergeCoveredRanges([[0, 60]], 60, 120), [[0, 120]]);

  // Delayed response from previous track must NEVER overwrite newer track selection
  let resolveFirst;
  const fetches = [];
  const engine = new CaptionsEngine({
    fetcher: (url, from) => {
      fetches.push({ url, from });
      if (fetches.length === 1) {
        return new Promise((r) => { resolveFirst = r; });
      }
      return Promise.resolve("WEBVTT\nNOTE velvet from=0.000 until=60.000 complete=1\n\n00:00:04.000 --> 00:00:06.000\nTrack 1 line\n");
    },
  });

  // auto_subtitle === 0 (falsy numeric ID) must be honored!
  engine.applyManifest({
    auto_subtitle: 0,
    subtitles: [
      { id: 0, label: "English", vtt_url: "/api/v1/streams/pid/subs/0.vtt" },
      { id: 1, label: "English · Signs", vtt_url: "/api/v1/streams/pid/subs/1.vtt" },
    ],
  }, 5);
  assert.equal(engine.activeTrackId, 0);

  // User switches to track 1 before track 0 finishes
  await engine.selectTrack(1, 5, true);
  assert.equal(engine.activeTrackId, 1);
  assert.deepEqual(engine.renderAt(5).bottom, ["Track 1 line"]);

  // Now delayed track 0 reply resolves — must be ignored!
  resolveFirst(vttWin0);
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(engine.activeTrackId, 1);
  assert.deepEqual(engine.renderAt(5).bottom, ["Track 1 line"]);

  // Explicit Off clears cues
  await engine.selectTrack(null, 5, true);
  assert.equal(engine.activeTrackId, null);
  assert.deepEqual(engine.renderAt(5), { top: [], bottom: [] });
});

test("Brain URL validation rejects non-HTTP schemes and embedded credentials", () => {
  assert.equal(normalizeBaseUrl("192.168.1.50:7420/"), "http://192.168.1.50:7420");
  assert.equal(normalizeBaseUrl("https://brain.tail.ts.net:7420"), "https://brain.tail.ts.net:7420");
  assert.equal(normalizeBaseUrl("javascript:alert(1)"), "");
  assert.equal(normalizeBaseUrl("http://user:pass@192.168.1.2:7420"), "");
  assert.equal(isSafeHttpUrl("file:///etc/passwd"), false);
  assert.equal(isSafeHttpUrl("https://cdn.example/video.mkv"), true);
});

test("buildStreamResolvePayload populates required ids, kind, title, and year for Brain /api/v1/streams/resolve", () => {
  const fromIndex = buildStreamResolvePayload(
    { media_id: "movie:438631" },
    { id: "movie:438631", ids: { tmdb: 438631, imdb: "tt1160419" }, kind: "movie", title: "Dune", year: 2021 },
    "webos-test-1"
  );
  assert.deepEqual(fromIndex, {
    media_id: "movie:438631",
    ids: { tmdb: 438631, imdb: "tt1160419" },
    kind: "movie",
    title: "Dune",
    year: 2021,
    device_id: "webos-test-1",
  });

  // Fallback when media item wasn't cached yet: infer tmdb id and series kind safely
  const inferred = buildStreamResolvePayload({ media_id: "series:1399", season: 1, episode: 2 }, null, "webos-test-1");
  assert.deepEqual(inferred, {
    media_id: "series:1399",
    ids: { tmdb: 1399 },
    kind: "series",
    title: "",
    season: 1,
    episode: 2,
    device_id: "webos-test-1",
  });
});

// ---------------- ABI v2: split hero / grid regions (the D-pad scroll contract) ----------------
const bit = (region) => 1 << region;

// What the shell hands back with the answer to `load`, a page and a failure alike.
const feedArg = load => load.gen * 2 + (load.append ? 1 : 0);

function trendingFeed(key, count, hasMore) {
  const items = [];
  for (let i = 0; i < count; i++) {
    items.push({
      id: "movie:" + (100 + i),
      kind: "movie",
      title: "Feature " + i,
      year: 1990 + (i % 30),
      overview: "A quiet story about wall number " + i + ", told in one unbroken evening.",
      runtime_mins: 90 + (i % 60),
      rating: 7 + (i % 10) / 10,
      genres: ["Drama"],
      poster_path: "/api/v1/artwork/poster/p" + i + ".jpg",
      backdrop_path: "/api/v1/artwork/backdrop/b" + i + ".jpg",
      clearlogo_path: "/api/v1/artwork/clearlogo/l" + i + ".svg",
    });
  }
  return JSON.stringify({ feed: key, title: "Trending Movies", section: "movies", page: 1, has_more: hasMore, items });
}

// Core parked on card 0 of a Trending wall of `count` posters, loaded the way the shell does
// it: drain the core's `load_feed` command and feed the page back.
async function wallHost(wasmName, count, hasMore) {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => -28800 });
  await host.loadFromBytes(readWasm(wasmName), 0);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  host.tick(0.016);
  host.drainCommands();
  if (host.u32("focus_zone") === ABI.FocusZone.content_grid) host.dpad(ABI.DpadAction.up, false);
  host.dpad(ABI.DpadAction.right, false);
  host.tick(0.016);
  const load = host.drainCommands().find((c) => c.cmd === "load_feed");
  assert.ok(load && load.feed, "entering Trending must request its feed");
  // `page` is 1-based and the first page replaces the wall: the shell must not treat a
  // non-zero page as an append (the core drops an append that has nothing to extend).
  assert.equal(load.page, 1);
  assert.equal(load.append, false);
  assert.equal(host.feed(ABI.FeedKind.feed, trendingFeed(load.feed, count, hasMore), feedArg(load)), 0);
  host.tick(0.016);
  host.dpad(ABI.DpadAction.down, false);
  host.tick(0.016);
  assert.equal(host.u32("focus_zone"), ABI.FocusZone.content_grid);
  assert.equal(host.u32("grid_count"), count);
  host.dirtyRegionMask();
  return host;
}

function snapshotBytes(host, mask) {
  const ptr = host.exports.velvet_snapshot(mask >>> 0) >>> 0;
  return new Uint32Array(host.memory.buffer)[ptr >>> 2];
}

test("ABI v5 appends the folder region and keeps every older region and household focus in place", () => {
  assert.equal(ABI.ABI_VERSION, 5);
  assert.equal(ABI.FocusZone.household, ABI.FocusZone.post_episode_actions + 1);
  assert.equal(ABI.REGION_COUNT, 13);
  assert.deepEqual(
    Object.keys(ABI.Region).sort((a, b) => ABI.Region[a] - ABI.Region[b]),
    ["chrome", "browse", "detail", "series", "picker", "overlays", "playback", "settings", "search", "wall", "hero", "grid", "collection"],
  );
  assert.equal(ABI.Region.hero, 10);
  assert.equal(ABI.Region.grid, 11);
  assert.equal(ABI.OFF.region_rev % 4, 0);
  assert.ok(ABI.OFF.region_rev + ABI.REGION_COUNT * 4 <= ABI.FRAME_BLOCK_BYTES);
});

for (const wasmName of ["velvet_core.wasm", "velvet_core_simd.wasm"]) {
  test(`Wasm32 core (${wasmName}) wall focus move dirties only hero + chrome, with a small hero payload`, async () => {
    const host = await wallHost(wasmName, 120, false);
    assert.equal(host.exports.velvet_abi_version() >>> 0, ABI.ABI_VERSION);

    host.dpad(ABI.DpadAction.right, false);
    host.tick(0.016);
    const mask = host.dirtyRegionMask();
    assert.equal(mask, bit(ABI.Region.hero) | bit(ABI.Region.chrome), "a focus move must not dirty browse or grid");
    const bytes = snapshotBytes(host, mask);
    assert.ok(bytes < 2048, `focus-move snapshot is ${bytes} bytes, want < 2 KB`);

    const snap = host.readSnapshot(mask);
    assert.deepEqual(Object.keys(snap).sort(), ["chrome", "hero"]);
    assert.equal(snap.hero.item.id, "movie:101");
    assert.equal(snap.hero.item.title, "Feature 1");
    assert.ok(snap.hero.item.overview.length > 0, "the hero carries the full focused title");
    assert.ok(typeof snap.hero.ends_at === "string" && snap.hero.ends_at.length > 0);
    assert.equal(snap.chrome.backdrop, "/api/v1/artwork/backdrop/b1.jpg");
    assert.ok(!("prev_backdrop" in snap.chrome), "the shell owns the outgoing backdrop layer");

    // The wall is its own region of slim cards; browse keeps only tabs / strip / status.
    const grid = host.readSnapshot(bit(ABI.Region.grid)).grid;
    assert.equal(grid.landscape, false);
    assert.equal(grid.items.length, 120);
    assert.deepEqual(Object.keys(grid.items[0]).sort(), ["backdrop", "id", "landscape", "poster", "poster_has_title", "progress", "title", "watched"]);
    assert.equal(grid.items[0].id, "movie:100");
    const browse = host.readSnapshot(bit(ABI.Region.browse)).browse;
    assert.equal(browse.tabs.length, 6);
    for (const moved of ["items", "hero", "ends_at"]) assert.ok(!(moved in browse), `browse must not carry ${moved}`);
  });

  test(`Wasm32 core (${wasmName}) feed loading flip dirties browse, never the grid`, async () => {
    // A short page that reports more: the first move inside the wall asks for page 2.
    const host = await wallHost(wasmName, 12, true);
    host.dpad(ABI.DpadAction.right, false);
    host.tick(0.016);
    const more = host.drainCommands().find((c) => c.cmd === "load_feed");
    assert.ok(more && more.append === true && more.page === 2, "paging must request an explicit append");
    assert.equal(more.gen, 1, "the next page belongs to the first page it follows");
    host.dirtyRegionMask();
    assert.equal(host.readSnapshot(bit(ABI.Region.browse)).browse.loading, true);

    host.feedFailed(ABI.FeedKind.feed, feedArg(more));
    host.tick(0.016);
    const mask = host.dirtyRegionMask();
    assert.ok((mask & bit(ABI.Region.browse)) !== 0, "the loading flip must dirty browse");
    assert.equal(mask & (bit(ABI.Region.grid) | bit(ABI.Region.hero)), 0, "a loading flip must not rebuild the wall or hero");
    const browse = host.readSnapshot(bit(ABI.Region.browse)).browse;
    assert.equal(browse.loading, false);
    assert.equal(browse.failed, true);
  });

  test(`Wasm32 core (${wasmName}) reports a null grid and hero in Search and Settings`, async () => {
    const host = await wallHost(wasmName, 12, false);
    for (const [row, section] of [[4, ABI.Section.search], [5, ABI.Section.settings]]) {
      host.dpad(ABI.DpadAction.left, false);
      if (host.u32("focus_zone") !== ABI.FocusZone.drawer) host.dpad(ABI.DpadAction.left, false);
      for (let guard = 0; guard < 8 && host.u32("drawer_idx") > 0; guard++) host.dpad(ABI.DpadAction.up, false);
      for (let i = 0; i < row; i++) host.dpad(ABI.DpadAction.down, false);
      host.dpad(ABI.DpadAction.select, false);
      host.tick(0.016);
      assert.equal(host.u32("section"), section);
      assert.deepEqual(host.readSnapshot(bit(ABI.Region.grid) | bit(ABI.Region.hero)), { hero: null, grid: null });
    }
  });
}

// ---------------- Wasm binary contract: i64-free JS boundary, strict MVP baseline ----------------
const VALTYPE = { 0x7f: "i32", 0x7e: "i64", 0x7d: "f32", 0x7c: "f64" };

function wasmReader(bytes) {
  let pos = 0;
  const r = {
    get pos() { return pos; },
    set pos(v) { pos = v; },
    byte() { return bytes[pos++]; },
    // LEB128 of any width; only the low 32 bits are kept (enough for every index and size here).
    leb() {
      let result = 0;
      let shift = 0;
      for (;;) {
        const b = bytes[pos++];
        if (shift < 32) result |= (b & 0x7f) << shift;
        shift += 7;
        if ((b & 0x80) === 0) break;
      }
      return result >>> 0;
    },
    name() {
      const len = r.leb();
      const s = Buffer.from(bytes.subarray(pos, pos + len)).toString("utf8");
      pos += len;
      return s;
    },
    limits() {
      const flags = r.byte();
      r.leb();
      if (flags & 1) r.leb();
      return flags;
    },
  };
  return r;
}

function parseWasm(bytes) {
  assert.deepEqual(Array.from(bytes.subarray(0, 8)), [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00], "wasm magic + version 1");
  const r = wasmReader(bytes);
  r.pos = 8;
  const mod = { types: [], importedFuncs: [], importedOther: [], funcTypes: [], exports: [], code: null, sectionIds: [] };
  while (r.pos < bytes.length) {
    const id = r.byte();
    const size = r.leb();
    const end = r.pos + size;
    mod.sectionIds.push(id);
    if (id === 1) {
      for (let n = r.leb(); n > 0; n--) {
        assert.equal(r.byte(), 0x60, "only function types are expected");
        const params = [];
        for (let p = r.leb(); p > 0; p--) params.push(r.byte());
        const results = [];
        for (let q = r.leb(); q > 0; q--) results.push(r.byte());
        mod.types.push({ params, results });
      }
    } else if (id === 2) {
      for (let n = r.leb(); n > 0; n--) {
        const module = r.name();
        const field = r.name();
        const kind = r.byte();
        if (kind === 0) {
          mod.importedFuncs.push({ name: module + "." + field, type: r.leb() });
        } else {
          mod.importedOther.push({ name: module + "." + field, kind });
          if (kind === 1) { r.byte(); r.limits(); } else if (kind === 2) { r.limits(); } else { r.byte(); r.byte(); }
        }
      }
    } else if (id === 3) {
      for (let n = r.leb(); n > 0; n--) mod.funcTypes.push(r.leb());
    } else if (id === 7) {
      for (let n = r.leb(); n > 0; n--) {
        const name = r.name();
        const kind = r.byte();
        mod.exports.push({ name, kind, index: r.leb() });
      }
    } else if (id === 10) {
      mod.code = { start: r.pos, end };
    }
    r.pos = end;
  }
  return mod;
}

// Scans every function body and returns the first opcode outside the WebAssembly 1.0 (MVP)
// instruction set, or null. MVP immediates are simple enough to walk without validating.
function firstNonMvpOpcode(bytes, mod) {
  const r = wasmReader(bytes);
  r.pos = mod.code.start;
  const count = r.leb();
  for (let f = 0; f < count; f++) {
    const size = r.leb();
    const end = r.pos + size;
    for (let groups = r.leb(); groups > 0; groups--) {
      r.leb();
      const vt = r.byte();
      if (!VALTYPE[vt]) return { func: f, what: "local type 0x" + vt.toString(16) };
    }
    while (r.pos < end) {
      const at = r.pos;
      const op = r.byte();
      const bad = () => ({ func: f, offset: at, what: "opcode 0x" + op.toString(16) });
      if (op === 0x02 || op === 0x03 || op === 0x04) {
        const bt = r.byte();
        if (bt !== 0x40 && !VALTYPE[bt]) return { func: f, offset: at, what: "multi-value block type" };
      } else if (op === 0x0c || op === 0x0d || op === 0x10 || (op >= 0x20 && op <= 0x24)) {
        r.leb();
      } else if (op === 0x0e) {
        for (let n = r.leb(); n >= 0; n--) r.leb();
      } else if (op === 0x11) {
        r.leb();
        if (r.byte() !== 0x00) return { func: f, offset: at, what: "call_indirect on a non-zero table" };
      } else if (op >= 0x28 && op <= 0x3e) {
        r.leb();
        r.leb();
      } else if (op === 0x3f || op === 0x40) {
        if (r.byte() !== 0x00) return { func: f, offset: at, what: "multi-memory" };
      } else if (op === 0x41 || op === 0x42) {
        r.leb();
      } else if (op === 0x43) {
        r.pos += 4;
      } else if (op === 0x44) {
        r.pos += 8;
      } else if (op <= 0x01 || op === 0x05 || op === 0x0b || op === 0x0f || op === 0x1a || op === 0x1b || (op >= 0x45 && op <= 0xbf)) {
        // no immediates
      } else {
        // 0xc0-0xc4 sign-extension, 0xfc saturating-trunc / bulk-memory, 0xfd SIMD,
        // 0xfe threads, 0xd0-0xd2 reference types, 0x12/0x13 tail calls, ...
        return bad();
      }
    }
    assert.equal(r.pos, end, "function body decode must land on the body end");
  }
  return null;
}

for (const wasmName of ["velvet_core.wasm", "velvet_core_simd.wasm"]) {
  test(`${wasmName} keeps i64 out of every JS import and export signature`, () => {
    const bytes = new Uint8Array(readWasm(wasmName));
    assert.ok(WebAssembly.validate(bytes));
    const mod = parseWasm(bytes);
    const sig = (typeIdx) => {
      const t = mod.types[typeIdx];
      assert.ok(t, "type index in range");
      return t.params.concat(t.results);
    };
    assert.deepEqual(mod.importedOther, [], "the core imports functions only (it owns and exports its memory)");
    assert.ok(mod.importedFuncs.some((imp) => imp.name === "env.velvet_host_now_unix"), "host clock import present");
    for (const imp of mod.importedFuncs) {
      assert.ok(!sig(imp.type).includes(0x7e), `import ${imp.name} has an i64 in its signature`);
    }
    const exportedFuncs = mod.exports.filter((e) => e.kind === 0);
    assert.ok(exportedFuncs.some((e) => e.name === "velvet_tick") && exportedFuncs.some((e) => e.name === "velvet_snapshot"));
    for (const exp of exportedFuncs) {
      const local = exp.index - mod.importedFuncs.length;
      const typeIdx = local < 0 ? mod.importedFuncs[exp.index].type : mod.funcTypes[local];
      assert.ok(!sig(typeIdx).includes(0x7e), `export ${exp.name} has an i64 in its signature`);
    }
    // Besides functions the only export is linear memory: no i64 (or any) globals cross the boundary.
    assert.deepEqual(mod.exports.filter((e) => e.kind !== 0).map((e) => e.name + ":" + e.kind), ["memory:2"]);
    // Same boundary through the engine's own reflection.
    const m = new WebAssembly.Module(bytes);
    for (const d of WebAssembly.Module.imports(m)) assert.equal(d.kind, "function");
    for (const d of WebAssembly.Module.exports(m)) assert.ok(d.kind === "function" || d.kind === "memory");
  });
}

test("velvet_core.wasm is strict WebAssembly MVP (webOS 5 / Chromium 68 baseline), SIMD build is not", () => {
  const mvpBytes = new Uint8Array(readWasm("velvet_core.wasm"));
  const mvp = parseWasm(mvpBytes);
  assert.ok(mvp.code, "code section present");
  assert.ok(!mvp.sectionIds.includes(12), "no DataCount section (bulk-memory)");
  assert.ok(!mvp.sectionIds.includes(13), "no Tag section (exception handling)");
  for (const t of mvp.types) {
    assert.ok(t.results.length <= 1, "no multi-value results");
    for (const vt of t.params.concat(t.results)) assert.ok(VALTYPE[vt], "only i32/i64/f32/f64 value types");
  }
  assert.equal(firstNonMvpOpcode(mvpBytes, mvp), null, "velvet_core.wasm must not use post-MVP instructions");

  // The scanner is not vacuous: the SIMD build trips it.
  const simdBytes = new Uint8Array(readWasm("velvet_core_simd.wasm"));
  assert.notEqual(firstNonMvpOpcode(simdBytes, parseWasm(simdBytes)), null);
});

// ---------------- Shell JS stays ES5 / Chromium 68 safe ----------------
test("ES5 lint catches the syntax Chromium 68 era shells must avoid", () => {
  assert.deepEqual(es5Violations('var a = b ? c : d; var re = /[/"]=>/g; x.catch(function () {}); var o = { of: 1, class: 2 }; // let => `'), []);
  for (const [code, what] of [
    ["let a = 1;", "`let`"],
    ["const a = 1;", "`const`"],
    ["var f = (a) => a;", "arrow function"],
    ["var s = `t`;", "template literal"],
    ["var v = a?.b;", "optional chaining `?.`"],
    ["var v = a ?? b;", "nullish coalescing `??`"],
    ["f(...args);", "spread / rest `...`"],
    ["async function f() { await g(); }", "`async`"],
    ["for (var x of xs) {}", "`of`"],
    ["class A {}", "`class`"],
    ["try { f(); } catch { g(); }", "optional catch binding"],
  ]) {
    assert.ok(es5Violations(code).some((v) => v.indexOf(what) === 0), `${code} should be flagged as ${what}`);
  }
});

for (const file of ["app.js", "brain.js", "core-host.js", "abi_layout.js", "platform.js", "captions.js", "nav-sounds.js", "player.js"]) {
  test(`js/${file} is ES5 / Chromium 68 safe (no let/const/arrows/?./??/spread/async)`, () => {
    const dir = file === "platform.js" ? path.resolve(__dirname, "..") : shellDir;
    const source = fs.readFileSync(path.join(dir, "js", file), "utf8");
    assert.deepEqual(es5Violations(source), []);
  });
}

test("styles.css avoids flexbox `gap` (unsupported before Chromium 84)", () => {
  const css = fs.readFileSync(path.join(shellDir, "styles.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const rule = /([^{}]+)\{([^{}]*)\}/g;
  let m;
  while ((m = rule.exec(css)) !== null) {
    if (/(^|[;\s])(row-|column-)?gap\s*:/.test(m[2]) && !/display\s*:\s*(inline-)?grid/.test(m[2])) {
      assert.fail("`gap` outside a grid container in rule: " + m[1].trim());
    }
  }
});

test("styles.css never leaves unfocused .action-btn:first-child highlighted and core defaults adaptive_color Off", async () => {
  const css = fs.readFileSync(path.join(shellDir, "styles.css"), "utf8");
  assert.ok(!/\.action-btn:first-child\b/.test(css), "unfocused first action button must not keep a dyed highlight");
  assert.ok(/\.brand-lockup-svg\s+\.swatch-against\s*\{[^}]*var\(--dye-with\)/.test(css));
  assert.ok(/\.brand-lockup-svg\s+\.swatch-sheen\s*\{[^}]*var\(--dye-sheen\)/.test(css));
  assert.ok(css.includes("--felt-wool-tile:"), "pressed wool felt tile token missing from webOS styles.css");
  assert.ok(css.includes("background-blend-mode: normal, soft-light"), "soft-light pressed wool blend missing from webOS styles.css");

  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 0);
  try {
    host.feed(ABI.FeedKind.settings, JSON.stringify({ default_felt: "bottle" }), 0);
    host.feed(ABI.FeedKind.home, JSON.stringify({
      brain_name: "Test Brain",
      rails: [{
        id: "continue-movies",
        section: "movies",
        title: "Continue Watching",
        card_style: "landscape",
        items: [{
          id: "movie:99",
          kind: "movie",
          title: "Teal Film",
          year: 2026,
          palette: { focus_rgb: [28, 126, 178], ambient_rgb: [10, 16, 24], on_focus_rgb: [242, 239, 234] }
        }]
      }]
    }), 0);
    host.tick(0.016);
    host.dpad(ABI.DpadAction.long_select, false); // open Detail
    host.tick(0.016);
    assert.equal(host.u32("screen_mode"), ABI.ScreenMode.detail);
    // Adaptive color defaults Off: ui_dye and focus_dye stay locked to Bottle Green, not Teal.
    assert.equal(host.u32("ui_dye"), ABI.DyeId.bottle);
    assert.equal(host.u32("focus_dye"), ABI.DyeId.bottle);
    // Turning Adaptive Color On switches Detail's ui_dye (and therefore brand-lockup-svg) to Teal.
    host.feed(ABI.FeedKind.settings, JSON.stringify({ default_felt: "oxblood", adaptive_color: true }), 0);
    host.tick(0.016);
    assert.equal(host.u32("ui_dye"), ABI.DyeId.teal);
  } finally {
    if (typeof host.destroy === "function") host.destroy();
  }
});

test("Wasm32 core with webOS platform flag gates Starfish-unsupported settings, populates all row values, and supports 3-column pointer clicks", async () => {
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => -28800 });
  // flags = 2 sets platform_webos = true
  await host.loadFromBytes(bytes, 2);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  host.tick(0.016);

  // Navigate to Settings via Drawer row 5
  host.dpad(ABI.DpadAction.left, false);
  for (let i = 0; i < 5; i++) host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  host.tick(0.016);
  assert.equal(host.u32("section"), ABI.Section.settings);

  const readSettings = () => host.readSnapshot(1 << ABI.Region.settings).settings;

  // Walk all 5 vertical tabs via settings_tabs and verify no gated rows appear and non-action rows have values + inspector
  const seenTabs = [];
  for (let t = 0; t < 5; t++) {
    assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.settings_tabs, t), true);
    host.tick(0.016);
    const s = readSettings();
    seenTabs.push(s.tab);
    const ids = s.rows.map((r) => r.id);
    assert.ok(!ids.includes("volume_leveling"), "webOS must hide volume_leveling");
    assert.ok(!ids.includes("frame_rate_delay_secs"));
    assert.ok(!ids.includes("audio_delay_ms"));
    assert.ok(!ids.includes("match_frame_rate"), "webOS must hide match_frame_rate");
    assert.ok(s.inspector && typeof s.inspector.title === "string" && s.inspector.title.length > 0, `tab ${s.tab} must expose inspector`);
    for (const row of s.rows) {
      if (row.kind !== "action") {
        assert.ok(typeof row.value === "string" && row.value.length > 0, `row ${row.id} on tab ${s.tab} must have a non-empty value`);
      }
    }
  }
  assert.deepEqual(seenTabs, [0, 1, 2, 3, 4]);

  // Jump back to tab 0 (Audio) via pointer click on settings_tabs
  assert.equal(host.pointer(ABI.PointerKind.click, ABI.FocusZone.settings_tabs, 0), true);
  host.tick(0.016);
  assert.equal(readSettings().tab, 0);

  // Hover Column 2 row 0 (Audio Output) via content_grid and press Right to enter Column 3 option ladder
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, 0), true);
  host.tick(0.016);
  assert.equal(host.u32("focus_zone"), ABI.FocusZone.content_grid);
  host.dpad(ABI.DpadAction.right, false);
  host.tick(0.016);
  assert.equal(host.u32("focus_zone"), ABI.FocusZone.settings_options);
  assert.equal(readSettings().options_focused, true);

  // Pointer click on Column 3 option 1 (Optical S/PDIF) applies it, emits set_playback_settings, and returns to content_grid
  host.drainCommands();
  assert.equal(host.pointer(ABI.PointerKind.click, ABI.FocusZone.settings_options, 1), true);
  host.tick(0.016);
  const cmds = host.drainCommands();
  assert.ok(cmds.some((c) => c.cmd === "set_playback_settings" && c.audio_output === "optical_spdif"));
  assert.equal(readSettings().rows[0].value, "Optical S/PDIF");
  assert.equal(host.u32("focus_zone"), ABI.FocusZone.content_grid);
});

test("Wasm32 pointer hover scrolls Settings Reset into view, returns to top, and resets scroll on tab switch", async () => {
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => -28800 });
  await host.loadFromBytes(bytes, 2);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  host.tick(0.016);

  // Navigate to Settings via Drawer row 5
  host.dpad(ABI.DpadAction.left, false);
  for (let i = 0; i < 5; i++) host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  host.tick(0.016);
  assert.equal(host.u32("section"), ABI.Section.settings);

  const settle = () => {
    for (let i = 0; i < 60; i++) host.tick(0.016);
  };
  const readSettings = () => host.readSnapshot(1 << ABI.Region.settings).settings;

  // Switch to the last (System) tab via pointer hover
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.settings_tabs, 4), true);
  settle();
  const sys = readSettings();
  const resetIdx = sys.rows.findIndex((r) => r.id === "reset_settings");
  assert.ok(resetIdx > 0, "System tab must include reset_settings as a scrollable row");
  assert.equal(host.f32("settings_scroll_y"), 0);

  // Magic Remote hover on Reset focuses it and scrolls settings_scroll_y so the row is not clipped
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, resetIdx), true);
  settle();
  assert.equal(host.u32("focus_zone"), ABI.FocusZone.content_grid);
  assert.equal(readSettings().row_idx, resetIdx);
  const scrolledY = host.f32("settings_scroll_y");
  assert.ok(scrolledY > 30, `expected Reset hover to scroll Settings list, got ${scrolledY}`);

  // Clicking Reset once arms it; re-hovering the same row preserves focus and reset arming
  assert.equal(host.pointer(ABI.PointerKind.click, ABI.FocusZone.content_grid, resetIdx), true);
  host.tick(0.016);
  assert.equal(readSettings().rows[resetIdx].armed, true);
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, resetIdx), true);
  host.tick(0.016);
  assert.equal(readSettings().rows[resetIdx].armed, true);

  // Moving pointer back to the first row disarms Reset and scrolls back to 0
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, 0), true);
  settle();
  assert.equal(readSettings().row_idx, 0);
  assert.equal(readSettings().rows[resetIdx].armed, false);
  assert.ok(host.f32("settings_scroll_y") < 0.5, `expected hover back to row 0 to scroll to 0, got ${host.f32("settings_scroll_y")}`);

  // Scroll back down to Reset, then switch via pointer to a short tab (Audio, tab 0): scroll snaps to 0 immediately
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.content_grid, resetIdx), true);
  settle();
  assert.ok(host.f32("settings_scroll_y") > 30);
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.settings_tabs, 0), true);
  host.tick(0.016);
  assert.equal(readSettings().tab, 0);
  assert.equal(readSettings().row_idx, 0);
  assert.equal(host.f32("settings_scroll_y"), 0);
});

test("Wasm32 core emits Pairing QR matrix when pairing info is fed", async () => {
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 2);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  host.tick(0.016);

  assert.equal(host.feed(ABI.FeedKind.pairing, JSON.stringify({
    pair_code: "123456",
    remote_url: "http://192.168.1.50:7420/remote?pair=123456",
    brain_name: "Living Room Brain",
    lan_url: "http://192.168.1.50:7420",
  }), 0), 0);
  host.tick(0.016);

  // Open Settings -> tab 3 (Remote) -> click phone_pairing row to open Pairing modal
  host.dpad(ABI.DpadAction.left, false);
  for (let i = 0; i < 5; i++) host.dpad(ABI.DpadAction.down, false);
  host.dpad(ABI.DpadAction.select, false);
  host.tick(0.016);
  assert.equal(host.pointer(ABI.PointerKind.hover, ABI.FocusZone.settings_tabs, 3), true);
  host.tick(0.016);
  const s = host.readSnapshot(1 << ABI.Region.settings).settings;
  const idx = s.rows.findIndex((r) => r.id === "phone_pairing");
  assert.ok(idx >= 0, "Remote tab must expose phone_pairing row");
  assert.ok(s.inspector && s.inspector.pairing_qr && s.inspector.pairing_qr.size >= 21, "inline inspector QR should render");
  assert.equal(host.pointer(ABI.PointerKind.click, ABI.FocusZone.content_grid, idx), true);
  host.tick(0.016);

  const ov = host.readSnapshot(1 << ABI.Region.overlays).overlays;
  assert.ok(ov.pairing !== null, "pairing modal should open");
  assert.equal(ov.pairing.pair_code, "123456");
  assert.ok(ov.pairing.qr && ov.pairing.qr.size >= 21, "QR matrix should be generated");
  assert.equal(ov.pairing.qr.bits.length, Math.ceil((ov.pairing.qr.size * ov.pairing.qr.size) / 4));
});

test("Brain helpers compose Search HomeSnapshot, merge Discovery lanes, and adapt Anime WorkDetail", () => {
  const existingHome = JSON.stringify({
    brain_name: "Home Brain",
    rails: [{ id: "continue", section: "home", title: "Continue Watching", card_style: "landscape", items: [{ id: "movie:1", kind: "movie", title: "Existing" }] }],
  });
  const composed = JSON.parse(composeSearchHomeSnapshot(existingHome, JSON.stringify({
    results: [
      { id: "movie:438631", kind: "movie", title: "Dune" },
      { id: "series:1399", kind: "series", title: "Dune: Prophecy" },
    ],
  }), JSON.stringify({
    connections: [{ kind: "person", id: "p:1", name: "Denis Villeneuve" }],
  })));
  assert.equal(composed.rails.length, 2);
  assert.equal(composed.rails[0].id, "continue");
  assert.equal(composed.rails[1].id, "search");
  assert.equal(composed.rails[1].section, "search");
  assert.equal(composed.rails[1].items.length, 2);
  assert.equal(composed.rails[1].entities.length, 1);

  const merged = JSON.parse(mergeDiscoveryPayloads(
    JSON.stringify({ categories: [{ id: "m1", section: "movies", group: "genres", label: "Sci-Fi" }] }),
    JSON.stringify({ categories: [{ id: "a1", section: "anime", group: "genres", label: "Shonen" }] }),
    JSON.stringify({ categories: [{ id: "w1", section: "wrestling", group: "lists", label: "PPV" }] })
  ));
  assert.equal(merged.categories.length, 3);

  // Custom addon shelves survive the anime merge, whether or not the anime catalog repeats them.
  const addonShelf = { id: "addoncat:lists:anime:cours", section: "anime", group: "list", label: "Cours" };
  for (const anime of [[addonShelf], []]) {
    const withAddons = JSON.parse(mergeDiscoveryPayloads(
      JSON.stringify({ categories: [{ id: "popular_anime", section: "anime", group: "list", label: "Popular" }, addonShelf] }),
      JSON.stringify({ categories: [{ id: "lens:films", section: "anime", group: "list", label: "Films" }, ...anime] }),
      null,
    ));
    assert.deepEqual(withAddons.categories.map((c) => c.id), ["popular_anime", "addoncat:lists:anime:cours", "lens:films"]);
  }

  const adapted = JSON.parse(adaptWorkDetailToSeries(JSON.stringify({
    work_id: 117,
    active_work_id: 118,
    item: { id: "al:117", kind: "anime", title: "Jujutsu Kaisen" },
    spine: [
      { work_id: 117, anilist_id: 113415, title: "Jujutsu Kaisen", label: "Season 1", episode_count: 24, watched_count: 24, rating: 8.6 },
      { work_id: 118, anilist_id: 145064, title: "Jujutsu Kaisen Season 2", label: "Season 2", episode_count: 23, watched_count: 5, rating: 8.9 },
    ],
    units: [
      { work_id: 118, unit: 1, title: "Hidden Inventory", overview: "", runtime_mins: 24, is_aired: true },
    ],
    total_units: 23,
    next_up: { work_id: 118, unit: 6, title: "It's Like That", resume_secs: 0, is_resume: false },
    extras: [{ id: "local:x", title: "Clean Opening", kind: "trailer" }],
  }), null, "anime:95479"));
  assert.equal(adapted.extras[0].id, "local:x");
  assert.equal(adapted.active_season, 2);
  assert.equal(adapted.seasons.length, 2);
  assert.equal(adapted.seasons[1].name, "Season 2");
  assert.equal(adapted.episodes.length, 1);
  assert.equal(adapted.episodes[0].episode, 1);
  assert.equal(adapted.work_native, true);
  assert.equal(adapted.request_media_id, "anime:95479");
  assert.equal(adapted.next_up.season, 2);
  assert.equal(adapted.next_up.episode, 6);
});

test("CaptionsEngine applies full 7-field appearance, safe rect, defaultMode, and original timing flag", async () => {
  const fetchedUrls = [];
  const engine = new CaptionsEngine({
    fetcher: (url) => {
      fetchedUrls.push(url);
      return Promise.resolve("WEBVTT\nNOTE velvet from=0.000 until=60.000 complete=1\n\n00:00:01.000 --> 00:00:05.000\nHello\n");
    },
  });
  engine.setAppearance({
    size: "large",
    style: "high_contrast",
    color: "gold",
    opacity: "solid",
    position: "raised",
    stream_styling: "as_authored",
    speaker_sfx: false,
    default_mode: "forced_only",
  });
  assert.equal(engine.size, "large");
  assert.equal(engine.style, "high_contrast");
  assert.equal(engine.color, "gold");
  assert.equal(engine.opacity, "solid");
  assert.equal(engine.position, "raised");
  assert.equal(engine.streamStyling, "as_authored");
  assert.equal(engine.speakerSfx, false);
  assert.equal(engine.defaultMode, "forced_only");

  // forced_only picks forced track, not regular dialogue track
  engine.applyManifest({
    auto_subtitle: 0,
    subtitles: [
      { id: 0, label: "English", forced: false, vtt_url: "/subs/0.vtt" },
      { id: 1, label: "English (Forced)", forced: true, vtt_url: "/subs/1.vtt" },
    ],
  }, 2);
  assert.equal(engine.activeTrackId, 1);

  await engine.setOriginalTiming(true, 2);
  assert.ok(fetchedUrls.some((u) => u.includes("original=1")), "original timing toggle should append original=1");
});

test("Wasm32 core exports POSTER_SIZES table, updates browse cols for compact, and surfaces blur_unwatched", async () => {
  assert.equal(ABI.LAYOUT.POSTER_SIZES.regular.cols, 6);
  assert.equal(ABI.LAYOUT.POSTER_SIZES.compact.cols, 8);
  assert.equal(ABI.LAYOUT.POSTER_SIZES.compact.w, 190);
  assert.equal(ABI.LAYOUT.POSTER_SIZES.compact.h, 285);

  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  host.feed(ABI.FeedKind.home, JSON.stringify({
    brain_name: "Test Brain",
    rails: [{
      id: "trending_movies",
      section: "movies",
      title: "Trending",
      card_style: "poster",
      items: Array.from({ length: 16 }, (_, i) => ({ id: `movie:${i + 1}`, kind: "movie", title: `Film ${i + 1}` })),
    }],
  }), 0);
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, 1);
  host.tick(0.016);
  const b0 = host.readSnapshot(1 << ABI.Region.browse).browse;
  assert.equal(b0.poster_size, "regular");
  assert.equal(b0.cols, 6);

  host.feed(ABI.FeedKind.settings, JSON.stringify({ poster_size: "compact", blur_unwatched_episodes: true }), 0);
  host.tick(0.016);
  const b1 = host.readSnapshot(1 << ABI.Region.browse).browse;
  assert.equal(b1.poster_size, "compact");
  assert.equal(b1.cols, 8);
  assert.equal(host.u32("grid_cols"), 8);
});

test("Wasm32 core hydrates the stored Library sort from settings and asks the shell to store a toggle (#156)", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  // Boot order: the shell feeds stored TV prefs before Brain data arrives.
  assert.equal(host.feed(ABI.FeedKind.settings, JSON.stringify({ library_sort: "az" }), 0), 0);
  host.feed(ABI.FeedKind.home, JSON.stringify({ rails: [] }), 0);
  host.feed(ABI.FeedKind.discovery, JSON.stringify({
    categories: [{ id: "library:movies", label: "My Library", group: "list", section: "movies" }],
    library: { enabled: true, library_only: true, sections: ["movies"] },
  }), 0);
  host.tick(0.016);
  const load = host.drainCommands().filter((c) => c.cmd === "load_feed").at(-1);
  assert.equal(load && load.feed, "library:all:az", "the first Library feed uses the stored sort");
  host.feed(ABI.FeedKind.feed, JSON.stringify({ feed: load.feed, title: "My Library", section: "library", page: 1,
    has_more: false, items: [{ id: "movie:1", kind: "movie", title: "Alpha" }] }), feedArg(load));
  host.tick(0.016);
  assert.equal(host.readSnapshot(1 << ABI.Region.browse).browse.library_sort, "az");

  const tabs = host.readSnapshot(1 << ABI.Region.browse).browse.tabs.length;
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, tabs);
  host.tick(0.016);
  const cmds = host.drainCommands();
  assert.deepEqual(cmds.find((c) => c.cmd === "set_library_sort"), { cmd: "set_library_sort", sort: "recent" });
  assert.equal(cmds.filter((c) => c.cmd === "load_feed").at(-1).feed, "library:all");
  assert.equal(host.readSnapshot(1 << ABI.Region.browse).browse.library_sort, "recent");
});

test("service status renders a bounded System inspector and clears account warnings", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  host.feed(ABI.FeedKind.home, fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8"), 0);
  const press = (key, count = 1) => {
    for (let i = 0; i < count; i++) host.dpad(ABI.DpadAction[key], false);
    host.tick(0.016);
  };
  press("left");
  press("down", 5);
  press("select");
  press("left");
  press("down", 4);
  press("right");
  const settings = () => host.readSnapshot(1 << ABI.Region.settings).settings;
  assert.equal(settings().tab, 4);
  const idx = settings().rows.findIndex(r => r.label === "Service status");
  assert.ok(idx >= 0);
  press("down", idx);
  assert.equal(ABI.FeedKind.service_status, 21);
  const status = { summary: "degraded", providers: [
    { provider: "premiumize", kind: "debrid", runtime_health: { state: "expired" } },
    { provider: "private", kind: "addon", runtime_health: { state: "unknown" } },
  ] };
  assert.equal(host.feed(ABI.FeedKind.service_status, JSON.stringify(status), 0), 0);
  host.tick(0.016);
  assert.equal(settings().rows[idx].warning, "expired");
  assert.match(JSON.stringify(settings().inspector), /Premiumize/);
  assert.doesNotMatch(JSON.stringify(settings().inspector), /private/);
  host.feed(ABI.FeedKind.service_status, "{}", 0);
  host.tick(0.016);
  assert.equal(settings().rows[idx].warning, undefined);
  assert.doesNotMatch(JSON.stringify(settings().inspector), /Premiumize/);
});

test("Wasm32 core filters the Library: facets in, filtered pages out, and one snapshot for the pill and the menu (#189)", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  assert.equal(ABI.FeedKind.library_facets, 22);
  assert.equal(ABI.FocusZone.library_filter, 28);
  let load;
  const drain = () => { const cmds = host.drainCommands(); load = cmds.filter(c => c.cmd === "load_feed").at(-1) || load; return cmds; };
  const feed = (kind, body, arg = kind === "feed" ? feedArg(load) : 0) => {
    assert.equal(host.feed(ABI.FeedKind[kind], JSON.stringify(body), arg), 0);
    host.tick(0.016);
  };
  const snap = () => host.readSnapshot((1 << ABI.Region.browse) | (1 << ABI.Region.overlays));
  const click = (zone, i) => { host.pointer(ABI.PointerKind.click, ABI.FocusZone[zone], i); host.tick(0.016); return drain(); };
  feed("home", { rails: [] });
  feed("discovery", { categories: [], library: { enabled: true, library_only: true, sections: ["movies", "tv"] } });
  const landed = drain();
  assert.deepEqual(landed.find(c => c.cmd === "fetch_library_facets"), { cmd: "fetch_library_facets", section: "all" });
  assert.deepEqual(landed.filter(c => c.cmd === "load_feed").at(-1), { cmd: "load_feed", feed: "library:all", page: 1, append: false, gen: load.gen });
  const unfiltered = load;
  feed("library_facets", { section: "all", genres: ["Noir"], tags: [], sources: [{ id: "local:a", label: "A" }] });
  feed("feed", { feed: "library:all", title: "L", section: "library", page: 1, has_more: false, items: [{ id: "movie:1", kind: "movie", title: "Alpha" }] });
  const tabs = snap().browse.tabs.length;
  assert.deepEqual(snap().browse.library_filter, { label: "Filter", active: false, focused: false });
  assert.equal(snap().overlays.library_filter, null);

  click("top_tabs", tabs + 1);
  let menu = snap().overlays.library_filter;
  assert.deepEqual(menu.rows.map(r => [r.id, r.base, r.options]),
    [["status", 0, ["All", "Unwatched", "In Progress"]], ["genre", 1024, ["All", "Noir"]]]);
  assert.ok(host.u32("overlay_mask") & ABI.OVERLAY.LIBRARY_FILTER);
  assert.deepEqual(click("library_filter", 1025).filter(c => c.cmd === "load_feed"),
    [{ cmd: "load_feed", feed: "library:all", page: 1, append: false, gen: unfiltered.gen + 1, genre: "Noir" }]);
  // What was asked for before the pick answers under the same key, and too late.
  feed("feed", { feed: "library:all", title: "L", section: "library", page: 1, has_more: false, items: [{ id: "movie:1", kind: "movie", title: "Alpha" }] }, feedArg(unfiltered));
  host.feedFailed(ABI.FeedKind.feed, feedArg(unfiltered));
  assert.equal(snap().browse.failed, false);
  assert.equal(host.u32("grid_count"), 0);
  menu = snap().overlays.library_filter;
  assert.deepEqual(menu.rows.map(r => [r.id, r.selected, r.cursor, r.focused]),
    [["status", 0, 0, false], ["genre", 1, 1, true], ["clear", 0, 0, false]]);
  assert.equal(snap().browse.loading, true);

  feed("feed", { feed: "library:all", title: "L", section: "library", page: 1, has_more: false, items: [] });
  host.dpad(ABI.DpadAction.back, false);
  host.tick(0.016);
  let browse = snap().browse;
  assert.deepEqual(browse.library_filter, { label: "Noir", active: true, focused: true });
  assert.deepEqual(browse.library_no_match, { title: "No titles match these filters", body: "Press OK to adjust filters." });
  // The empty wall is a click on its tab.
  assert.deepEqual(click("top_tabs", browse.tab).filter(c => c.cmd === "load_feed"),
    [{ cmd: "load_feed", feed: "library:all", page: 1, append: false, gen: load.gen }]);
  browse = snap().browse;
  assert.equal(browse.library_filter.active, false);
  assert.equal(browse.library_no_match, null);

  // A failed facets request ends the wait.
  host.feedFailed(ABI.FeedKind.library_facets);
  host.feedFailed(ABI.FeedKind.feed, feedArg(load));
  host.tick(0.016);
  assert.equal(snap().browse.failed, true);
});

test("a facets body the core refuses still ends the wait and redraws at once", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  const give = (kind, body, arg) => host.feed(ABI.FeedKind[kind], body, arg || 0);
  give("home", JSON.stringify({ rails: [] }));
  give("discovery", JSON.stringify({ categories: [], library: { enabled: true, library_only: true, sections: ["movies", "tv"] } }));
  host.tick(0.016);
  give("library_facets", JSON.stringify({ section: "all", genres: ["Noir"] }));
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, host.readSnapshot(1 << ABI.Region.browse).browse.tabs.length + 1);
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.library_filter, 1025);
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, 0);
  host.dpad(ABI.DpadAction.back, false);
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, host.readSnapshot(1 << ABI.Region.browse).browse.tab + 1);
  host.tick(0.016);
  // The next tab answers with nothing under the pick, which may still go with that tab's facets.
  const load = host.drainCommands().filter(c => c.cmd === "load_feed").at(-1);
  assert.equal(load.genre, "Noir");
  give("feed", JSON.stringify({ feed: load.feed, title: "L", section: "library", page: 1, has_more: false, items: [] }), feedArg(load));
  host.tick(0.016);
  assert.equal(host.readSnapshot(1 << ABI.Region.browse).browse.loading, true);
  host.dirtyRegionMask();
  assert.notEqual(give("library_facets", "{}"), 0);
  // No input and no timer in between.
  host.tick(0.001);
  assert.ok(host.dirtyRegionMask() & (1 << ABI.Region.browse));
  assert.equal(host.readSnapshot(1 << ABI.Region.browse).browse.loading, false);
});

test("Wasm32 core opens a folder card from a custom tab, sorts it, plays a video and a film's extra", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  const { Region, FocusZone: FZ, DpadAction: DPAD, PointerKind, ScreenMode } = ABI;
  let sent = [];
  const settle = () => { host.tick(0.016); sent = sent.concat(host.drainCommands()); };
  const give = (kind, body, arg = 0) => { assert.equal(host.feed(ABI.FeedKind[kind], JSON.stringify(body), arg), 0); settle(); };
  const press = action => { host.dpad(DPAD[action], false); settle(); };
  const click = (zone, i) => { host.pointer(PointerKind.click, FZ[zone], i); settle(); };
  const last = cmd => sent.filter(c => c.cmd === cmd).at(-1);
  const region = name => host.readSnapshot(1 << Region[name])[name];

  give("home", { rails: [] });
  give("discovery", { categories: [], library: { enabled: true, library_only: true, sections: ["movies"],
    has_collections: true, custom_tabs: [{ id: "kids", label: "Kids & Family" }] } });
  const labels = region("browse").tabs.map(t => t.label);
  assert.deepEqual(labels.slice(-2), ["Kids & Family", "Collections"]);

  click("top_tabs", labels.length - 2);
  assert.equal(last("load_feed").feed, "library:custom:kids");
  assert.equal(last("fetch_library_facets").section, "custom:kids");
  give("feed", { feed: "library:custom:kids", title: "Kids & Family", section: "library", page: 1, has_more: false, items: [
    { id: "collection:trips", kind: "movie", title: "Trips" }, { id: "movie:7", kind: "movie", title: "Seven" }] }, feedArg(last("load_feed")));
  press("down");
  assert.equal(host.u32("focus_zone"), FZ.content_grid);
  assert.equal(region("hero").ok_label, "Open");
  assert.equal(region("hero").has_details, false);

  press("select");
  assert.equal(host.u32("screen_mode"), ScreenMode.collection);
  const load = last("load_collection");
  assert.equal(load.id, "collection:trips");
  const videos = { id: "collection:trips", title: "Trips", items: [
    { media_id: "local:a", title: "Alps", filename: "Alps.mp4", duration_secs: 1200, added_at: "2026-05-01T10:00:00Z",
      progress: { position_secs: 300, duration_secs: 1200, percent: 25, watched: false } },
    { media_id: "local:b", title: "Beach", filename: "Beach.mp4", duration_secs: 600, added_at: "2026-07-01T10:00:00Z" }] };
  give("collection", videos, load.gen + 1);
  assert.deepEqual(region("collection").items, [], "an answer to another request is not shown");
  give("collection", videos, load.gen);
  assert.deepEqual(region("collection").items.map(c => [c.index, c.title, c.percent, c.resume]),
    [[0, "Alps", 25, true], [1, "Beach", 0, false]]);
  click("collection_sort", 0);
  assert.deepEqual(region("collection").items.map(c => c.title), ["Beach", "Alps"]);
  sent = [];
  click("collection_list", 0);
  assert.ok(sent.some(c => JSON.stringify(c).includes('"local:b"')), "OK plays the video under its own id");
  press("back");
  if (host.u32("screen_mode") !== ScreenMode.browse) press("back");
  assert.equal(host.u32("screen_mode"), ScreenMode.browse);
  assert.equal(host.u32("focus_zone"), FZ.content_grid);
  assert.equal(region("collection"), null);
  assert.equal(region("hero").item.id, "collection:trips");

  press("right");
  press("long_select");
  assert.equal(host.u32("screen_mode"), ScreenMode.detail);
  const ask = last("load_extras");
  assert.equal(ask.media_id, "movie:7");
  give("extras", { extras: [{ id: "local:x", title: "Making Seven", kind: "behind_the_scenes", duration_secs: 480 }] }, ask.gen);
  const detail = region("detail");
  assert.equal(detail.extra_count, 1);
  assert.equal(detail.extras[0].title, "Making Seven");
  sent = [];
  click("detail_extras", 0);
  assert.ok(sent.some(c => JSON.stringify(c).includes('"local:x"')), "OK plays the extra under its own id");
});

test("Wasm32 core walks Collections, its smart playlists and the wall with the D-pad alone", async () => {
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(readWasm("velvet_core.wasm"), 0);
  const { Region, FocusZone: FZ, DpadAction: DPAD, PointerKind } = ABI;
  let sent = [];
  const settle = () => { host.tick(0.016); sent = sent.concat(host.drainCommands()); };
  const give = (kind, body, arg = 0) => { assert.equal(host.feed(ABI.FeedKind[kind], JSON.stringify(body), arg), 0); settle(); };
  const press = action => { host.dpad(DPAD[action], false); settle(); };
  const last = cmd => sent.filter(c => c.cmd === cmd).at(-1);
  const browse = () => host.readSnapshot(1 << Region.browse).browse;
  const zone = () => host.u32("focus_zone");
  const places = () => browse().strip.map(p => p.label);
  const page = () => {
    const load = last("load_feed");
    give("feed", { feed: load.feed, section: "library", page: 1, has_more: false, items: [
      { id: "movie:1", kind: "movie", title: "One" }, { id: "movie:2", kind: "movie", title: "Two" }] }, feedArg(load));
    return load;
  };
  const shelf = (id, label) => ({ id, label, feed: "library:shelf:" + id });
  const catalog = library => ({ categories: [], library: { enabled: true, library_only: true, sections: ["movies"], ...library } });
  const both = { has_collections: true, shelves: [shelf("new", "New to You"), shelf("noir", "Noir")] };

  give("home", { rails: [] });
  // Folders alone are the whole tab, as before.
  give("discovery", catalog({ has_collections: true }));
  while (browse().tabs[browse().tab].label !== "Collections") press("right");
  page();
  assert.deepEqual(browse().strip, []);
  press("down");
  assert.equal(zone(), FZ.content_grid);
  press("up");
  assert.equal(zone(), FZ.top_tabs);

  give("discovery", catalog(both));
  assert.equal(browse().tabs.filter(t => /Collections|New|Noir/.test(t.label)).length, 1, "the top bar stays as it is");
  assert.deepEqual(places(), ["Folders", "New to You", "Noir"]);
  assert.equal(page().feed, "library:collections");
  press("down");
  assert.equal(zone(), FZ.category_strip);
  press("right");
  assert.equal(browse().strip_idx, 1);
  const own = last("load_feed");
  assert.equal(own.feed, "library:shelf:new");
  assert.ok(!("sort" in own), "its own order is the Brain's to know");
  assert.equal(last("fetch_library_facets").section, "shelf:new");
  assert.deepEqual([browse().library_sort, browse().library_sort_label], ["playlist", "Playlist"]);
  give("library_facets", { section: "shelf:new", genres: ["Noir"], tags: [], sources: [] });
  page();
  press("down");
  assert.equal(zone(), FZ.content_grid);
  press("up");
  assert.equal(zone(), FZ.category_strip);
  press("up");
  assert.equal(zone(), FZ.top_tabs);
  press("up");
  assert.equal(browse().library_sort_focused, true);
  press("select");
  assert.equal(page().feed, "library:shelf:new:recent");
  press("right");
  press("select");
  press("down");
  press("right");
  press("select");
  press("back");
  const filtered = last("load_feed");
  assert.deepEqual([filtered.feed, filtered.genre], ["library:shelf:new:recent", "Noir"]);
  page();

  // Its last title was watched: the folders are next, and focus is somewhere that is there.
  press("down");
  press("down");
  press("down");
  assert.equal(zone(), FZ.content_grid);
  sent = [];
  give("history_action", { action: "watch_changed", ok: true, media_id: "movie:1" });
  assert.deepEqual(last("load_discovery"), { cmd: "load_discovery", after_watching: true });
  assert.equal(last("load_feed").feed, "library:shelf:new:recent");
  give("discovery", { after_watching: true, ...catalog({ ...both, shelves: both.shelves.slice(1) }) });
  assert.deepEqual([places(), browse().strip_idx], [["Folders", "Noir"], 0]);
  assert.equal(last("load_feed").feed, "library:collections");
  assert.equal(zone(), FZ.category_strip);

  host.pointer(PointerKind.click, FZ.category_strip, 1);
  settle();
  assert.equal(last("load_feed").feed, "library:shelf:noir");
  // Only playlists: no folders to go to.
  give("discovery", catalog({ shelves: both.shelves }));
  assert.deepEqual([places(), browse().strip_idx], [["New to You", "Noir"], 1]);
});
