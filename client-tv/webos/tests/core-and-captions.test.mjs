import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const webosDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(webosDir, "../..");

const ABI = require(path.join(webosDir, "js/abi_layout.js"));
const { CoreHost } = require(path.join(webosDir, "js/core-host.js"));
const { CaptionsEngine, parseWebVtt, mergeCoveredRanges, activeCuesAt } = require(path.join(webosDir, "js/captions.js"));
const { normalizeBaseUrl, isSafeHttpUrl, buildStreamResolvePayload } = require(path.join(webosDir, "js/brain.js"));

for (const wasmName of ["velvet_core.wasm", "velvet_core_simd.wasm"]) {
  test(`Wasm32 core (${wasmName}) instantiates, replays contract home/series/streams, and enforces pointer rules`, async () => {
    const bytes = fs.readFileSync(path.join(webosDir, "wasm", wasmName));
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
  const bytes = fs.readFileSync(path.join(webosDir, "wasm", "velvet_core.wasm"));
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 0);
  const homeJson = fs.readFileSync(path.join(repoRoot, "testdata/contract/home.json"), "utf8");
  assert.equal(host.feed(ABI.FeedKind.home, homeJson, 0), 0);
  assert.equal(ABI.FeedKind.brain_update, 20);

  // Drawer -> Settings (drawer row 4).
  host.dpad(ABI.DpadAction.left, false);
  for (let i = 0; i < 4; i++) host.dpad(ABI.DpadAction.down, false);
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
    release_url: "https://github.com/0xBreadguy/velvet/releases/tag/v9.9.0", enabled: true, install_kind: "tarball",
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
