import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import ABI from "../js/abi_layout.js";
import coreHost from "../js/core-host.js";

const read = file => fs.readFileSync(new URL(file, import.meta.url));
const flush = () => new Promise(resolve => setImmediate(resolve));
const movie = { type: "play_media", media_id: "movie:7" };
const top = { id: "top", score: 10, cached: true };
const manual = { id: "manual", score: 5, cached: false };
const bookmark = { position_secs: 750, duration_secs: 3000, percent: 25, watched: false };

// Run each shell with its own state and no TV boot. Keep the real Brain adapters.
function shell(globals = {}) {
  const context = vm.createContext({
    VELVET_ABI: ABI, URL, localStorage: { getItem: () => null },
    requestAnimationFrame: () => 1, document: { getElementById: () => null }, ...globals,
  });
  vm.runInContext(read("../js/brain.js").toString(), context);
  vm.runInContext(read("../js/player.js").toString(), context);
  context.module = { exports: {} };
  vm.runInContext(read("../js/app.js").toString().replace("module.exports = {", `
    applyFrameBlock = applySnapshots = function () {};
    module.exports = { state, handleWsEvent, executeCommand, computeResumeSecs,
      loadPlaybackQueueForEpisode, renderSeries, bindInput, stepFrame,
  `), context);
  const api = context.module.exports;
  const brain = new context.VelvetBrain.BrainClient();
  const started = [], feeds = [];
  brain.connected = true;
  brain.getHomeRaw = async () => "{}";
  brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: top, candidates: [top, manual] });
  brain.playStream = async () => ({ direct_url: "fixture.mp4" });
  api.state.brain = brain;
  api.state.core = {
    feed: (kind, raw) => feeds.push([kind, JSON.parse(raw)]),
    readSnapshot: () => api.state.snapshots,
  };
  api.state.player = { active: true, start: async opts => started.push(opts), stop() {} };
  return { ...api, brain, started, feeds, Player: context.VelvetStarfishPlayer };
}

test("handoff honors a named source and explicit playhead, including zero", async () => {
  const { brain, handleWsEvent, started } = shell();
  brain._indexMediaItem({ id: movie.media_id, progress: bookmark });
  for (const start_secs of [undefined, 600, 0, -1]) {
    handleWsEvent({ ...movie, start_secs, stream_id: start_secs == null ? null : manual.id });
    await flush();
  }
  assert.deepEqual(started.map(o => [o.streamId, o.startSecs, o.protectBookmark]), [
    ["top", 750, false], ["manual", 600, false], ["manual", 0, true], ["manual", 750, false],
  ]);
});

test("picker keeps the handoff or Start Fresh even over the same playing title", async () => {
  for (const [intent, expected] of [[{ start_secs: 45 }, 45], [{ start_from_beginning: true }, 0]]) {
    const { brain, state, started, handleWsEvent, executeCommand } = shell();
    const host = state.core = await loadCore();
    brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: expected ? top : null, candidates: [manual, top] });
    brain._indexMediaItem({ id: movie.media_id, progress: bookmark });
    Object.assign(state.player, { mediaId: movie.media_id, video: { currentTime: 33 } });
    handleWsEvent({ ...movie, ...intent, stream_id: "gone" });
    await flush();
    assert.equal(started.length, 0);
    host.dpad(ABI.DpadAction.select, false);
    const pick = host.drainCommands().find(c => c.cmd === "play_stream");
    assert.equal(pick?.stream_id, manual.id);
    executeCommand(pick);
    await flush();
    assert.deepEqual(started.map(o => [o.streamId, o.startSecs, o.protectBookmark]), [["manual", expected, !expected]]);
  }
});

test("both remote Stop commands cancel resolves and release late leases", async () => {
  for (const stop of [{ type: "stop" }, { type: "playback_control", action: "stop" }]) {
    for (const phase of ["resolveStreamsRaw", "playStream"]) {
      const { brain, started, handleWsEvent } = shell();
      const pending = Promise.withResolvers();
      const released = [];
      brain[phase] = () => pending.promise;
      brain.releaseStream = id => released.push(id);
      handleWsEvent(movie);
      await flush();
      handleWsEvent(stop);
      pending.resolve(phase === "playStream" ? { lease_id: "late", url: "late.mp4" } : JSON.stringify({ auto_play: top }));
      await flush();
      assert.deepEqual(started, []);
      assert.deepEqual(released, phase === "playStream" ? ["late"] : []);
    }
  }
});

test("automatic launch needs a Brain pick and retries only eligible backups", async () => {
  const { brain, started, feeds, handleWsEvent } = shell();
  const blocked = [manual, { ...top, id: "zero", score: 0 }, { ...top, id: "veto", veto: 1 },
    { ...top, id: "negative", score: -1 }, { ...top, id: "unsupported", veto_line: "unsupported" }];
  const candidates = [top, ...blocked, { ...top, id: "backup" }];
  for (const auto_play of [null, ...blocked, top]) {
    brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play, candidates });
    brain.playStream = async req => {
      if (req.stream_id === top.id) throw new Error("unavailable");
      return { url: "backup.mp4" };
    };
    handleWsEvent(movie);
    await flush();
  }
  assert.deepEqual(feeds.map(([kind]) => kind), Array(blocked.length + 1).fill(ABI.FeedKind.streams));
  assert.deepEqual(started.map(o => o.streamId), ["backup"]);
});

const series = "series:77";
const seasonData = season => ({
  media_id: series, season,
  episodes: [1, 2].map(episode => ({ season, episode, title: "Episode " + episode })),
});

test("Specials stay season zero in detail and playback requests", async () => {
  const { brain, state, executeCommand } = shell();
  const requested = [];
  brain.getSeasonRaw = async (_, season) => { requested.push(season); return JSON.stringify(seasonData(season)); };
  state.playbackQueueCtx = { series_id: series, loaded_season: 1 };
  for (const cmd of ["load_season", "load_playback_season"]) executeCommand({ cmd, tmdb_id: 77, season: 0 });
  assert.deepEqual(requested, [0, 0]);
});

test("episode progress overrides title progress and responds to watched edits", async () => {
  const { brain, computeResumeSecs, handleWsEvent } = shell();
  const data = seasonData(2);
  data.episodes[0].progress = bookmark;
  brain.requestRaw = async () => JSON.stringify(data);
  brain.postJson = async () => ({});
  await brain.getSeasonRaw(77, 2);
  const resume = fresh => computeResumeSecs(series, 2, 1, fresh);
  brain._indexMediaItem({ id: series, progress: { ...bookmark, position_secs: 500, season: 1, episode: 1 } });
  assert.equal(resume(false).startSecs, 750);
  assert.equal(computeResumeSecs(series, 1, 1, false).startSecs, 500);
  assert.equal(computeResumeSecs(series, 2, 2, false).startSecs, 0);
  assert.equal(resume(true).startSecs, 0);
  assert.equal(resume(true).hadBookmark, true);
  await brain.markWatched({ media_id: series, season: 2, episode: 1, watched: true });
  assert.equal(resume(false).startSecs, 0);
  handleWsEvent({ type: "watch_progress", progress: { ...bookmark, media_id: series, season: 2, episode: 1 } });
  assert.equal(resume(false).startSecs, 750);
  handleWsEvent({ type: "history_removed", media_id: series });
  assert.equal(resume(false).startSecs, 0);
});

test("Start Fresh protects the episode bookmark for the first two minutes", async () => {
  const { brain, state, Player, executeCommand } = shell({ setInterval: () => 1, clearInterval() {} });
  const video = { style: {}, duration: 3000, addEventListener() {}, play() {}, load() {} };
  state.player = new Player({ video, brain });
  const reports = [];
  brain.postProgress = p => reports.push(p.position_secs);
  brain.playStream = async () => ({ direct_url: "https://example.test/movie" });
  brain.getSeriesRaw = async () => JSON.stringify({ active_season: 2, ...seasonData(2) });
  brain.getSegments = async () => null;
  brain.indexEpisode(series, 2, 1, bookmark);
  executeCommand({ cmd: "play_media", media_id: series, season: 2, episode: 1, start_from_beginning: true });
  await flush();
  for (const pos of [15, 119, 120]) {
    video.currentTime = pos;
    state.player._reportProgress(false, false);
  }
  assert.deepEqual(reports, [120]);
});

test("saved and history variants bypass the catalog cache", async () => {
  const { brain } = shell();
  let revision = 0;
  brain.requestRaw = async () => JSON.stringify({ revision });
  const readAll = () => Promise.all(["saved_movies", "history_tv", "trending_tv"].map(async key =>
    JSON.parse(await brain.getFeedRaw(key, 1)).revision));
  assert.deepEqual(await readAll(), [0, 0, 0]);
  revision++;
  assert.deepEqual(await readAll(), [1, 1, 0]);
});

test("Up Next uses the playing season when series detail defaults elsewhere", async () => {
  const { state, brain, loadPlaybackQueueForEpisode } = shell();
  brain.getSegments = async () => null;
  brain.requestRaw = async url => JSON.stringify(url.endsWith("/season/2") ? seasonData(2)
    : { active_season: 1, ...seasonData(1) });
  loadPlaybackQueueForEpisode(series, 2, 1, "session");
  await flush();
  assert.equal(state.playbackQueueCtx.episodes[0].season, 2);
  assert.equal(state.playbackQueueCtx.next_episode.episode, 2);
});

test("only the latest tray request can replace episodes in its own queue", async () => {
  for (const change of ["show", "newer", "cached", "playback"]) {
    const { brain, state, executeCommand } = shell();
    const pending = Promise.withResolvers();
    brain.getSeasonRaw = (_, sn) => sn === 2 ? pending.promise : Promise.resolve(JSON.stringify(seasonData(sn)));
    const host = state.core = await loadCore();
    host.setPlaybackClock(true, false, 30, 1800);
    state.playbackQueueCtx = {
      active: true, series_id: series, show_title: "Show", episode_title: "One",
      current_season: 1, current_episode: 1, loaded_season: 1, episodes: seasonData(1).episodes,
      seasons: [1, 2, 3].map(season_number => ({ season_number, name: "Season", episode_count: 2 })),
    };
    assert.equal(host.feed(ABI.FeedKind.playback_queue, JSON.stringify(state.playbackQueueCtx), 0), 0);
    function key(action) {
      host.dpad(ABI.DpadAction[action], false);
      for (const cmd of host.drainCommands()) if (cmd.cmd === "load_playback_season") executeCommand(cmd);
    }
    ["down", "down", "up", "right"].forEach(key);
    assert.equal(host.readSnapshot(1 << ABI.Region.playback).playback.tray.season_idx, 1);
    if (change === "show") state.playbackQueueCtx = { series_id: "series:88", loaded_season: 1 };
    if (change === "playback") state.playGen++;
    if (change === "newer") key("right");
    if (change === "cached") key("left");
    await flush();
    pending.resolve(JSON.stringify(seasonData(2)));
    await flush();
    assert.equal(state.playbackQueueCtx.loaded_season, change === "newer" ? 3 : 1, change);
  }
});

test("native queues map spine positions to work IDs for units and timeline", async () => {
  for (const [id, season, work_id] of [["al:123", 2, 41], ["work:41", 2, 41], ["work:59", 1, 59]]) {
    const { brain, state, loadPlaybackQueueForEpisode } = shell();
    const calls = [];
    brain.requestRaw = async () => JSON.stringify({
      item: { id, title: "Show" }, work_id, active_work_id: 41,
      spine: [{ work_id: 41 }, { work_id: 59 }], units: [{ unit: 1 }], total_units: 1,
    });
    brain.requestJson = async url => {
      calls.push(url);
      return { total: 2, units: [{ unit: 1 }, { unit: 2 }] };
    };
    loadPlaybackQueueForEpisode(id, season, 1, "session");
    await flush();
    assert.equal(state.playbackQueueCtx?.next_episode?.episode, 2);
    assert.ok(calls.includes("/api/v1/works/59/units/1/timeline"));
    assert.ok(calls.some(url => url.startsWith("/api/v1/works/59/units?")));
  }
});

test("native tray playback uses the selected part on the wire and its display season in the queue", async () => {
  const { state, brain, executeCommand, started } = shell();
  const id = "al:123";
  const requests = [];
  brain.requestRaw = async () => JSON.stringify({
    item: { id, title: "Show" }, work_id: 41, active_work_id: 59,
    spine: [{ work_id: 41, media_id: id }, { work_id: 59, media_id: "al:456" }],
    units: [{ unit: 1 }, { unit: 2 }], total_units: 2,
  });
  brain.getSegments = async () => null;
  const resolve = brain.resolveStreamsRaw, play = brain.playStream;
  brain.resolveStreamsRaw = req => { requests.push([req.media_id, req.season]); return resolve(req); };
  brain.playStream = req => { requests.push([req.media_id, req.season]); return play(req); };
  executeCommand({ cmd: "load_work", media_id: id });
  await flush();
  executeCommand({ cmd: "play_next_episode", media_id: id, season: 2, episode: 1 });
  await flush();
  assert.deepEqual(requests, [["al:456", 1], ["al:456", 1]]);
  assert.deepEqual(started.map(o => [o.mediaId, o.season]), [["al:456", 1]]);
  assert.equal(state.playbackQueueCtx.current_season, 2);
  assert.equal(state.playbackQueueCtx.next_episode.episode, 2);
});

async function loadCore() {
  const host = new coreHost.CoreHost(ABI, { nowUnix: () => 1795984920, utcOffsetSecs: () => 0 });
  const wasm = ["../wasm/", "../../engine/zig-out/web/"].map(dir =>
    new URL(dir + "velvet_core.wasm", import.meta.url)).find(file => fs.existsSync(file));
  await host.loadFromBytes(fs.readFileSync(wasm), 0);
  return host;
}

test("House Lights dims after 25 seconds through the idle scheduler", async () => {
  let callback, elapsed = 0;
  const { state, stepFrame } = shell({
    requestAnimationFrame(fn) { callback = () => fn(elapsed += 1000 / 60); return 1; },
    setTimeout(fn, delay) { callback = () => { elapsed += delay; fn(); }; return 1; },
  });
  const host = state.core = await loadCore();
  host.setPlaybackClock(true, true, 600, 3000);
  stepFrame(++elapsed);
  for (let i = 0; i < 2000 && !host.f32("house_veil"); i++) callback();
  assert.ok(host.f32("house_veil") > 0 && elapsed >= 25000 && elapsed < 26000, String(elapsed));
});

async function seriesInput() {
  const nodes = new Map();
  const node = () => ({
    children: [], style: {}, dataset: {}, hidden: true,
    appendChild(child) { child.parentElement = this; this.children.push(child); },
    addEventListener(type, fn) { this[type] = fn; },
  });
  const document = {
    ...node(), body: node(), createElement: node,
    getElementById(id) {
      if (!nodes.has(id)) nodes.set(id, node());
      return nodes.get(id);
    },
  };
  const { state, renderSeries, bindInput } = shell({ document, window: node() });
  const host = state.core = await loadCore();
  const { journeys, feeds, fixtures } = JSON.parse(read("../../engine/src/dpad_journeys.json"));
  const journey = journeys.find(j => j.name === "series-playback-rail");
  for (const step of journey.steps) {
    if (step.key) host.dpad(ABI.DpadAction[step.key], false);
    else {
      const feed = feeds[fixtures[journey.fixture][step.feed || "initial"]];
      assert.equal(host.feed(ABI.FeedKind[feed.kind], JSON.stringify(feed.payload), 0), 0);
    }
    host.tick(1 / 60);
    host.drainCommands();
    if (step.feed === "series") break;
  }
  bindInput();
  const snapshot = () => host.readSnapshot(1 << ABI.Region.series).series;
  renderSeries(snapshot());
  const row = nodes.get("series-episodes").children[1];
  const chip = row.children.find(child => child.className === "ep-mark-chip");
  assert.equal(chip.textContent, "Mark watched");
  return { host, snapshot, row, chip, click: target => nodes.get("stage").click({ target }) };
}

test("direct chip click marks the pointed episode like Right + OK, while the row plays", async () => {
  for (const input of ["dpad", "chip", "row"]) {
    const { host, snapshot, row, chip, click } = await seriesInput();
    if (input === "dpad") {
      for (const key of ["down", "right", "select"]) host.dpad(ABI.DpadAction[key], false);
    } else click(input === "row" ? row : chip);
    host.tick(1 / 60);
    const actions = host.drainCommands().filter(c => c.cmd === "play_media" || c.cmd === "mark_watched");
    assert.deepEqual(actions.map(c => [c.cmd, c.episode]), [[input === "row" ? "play_media" : "mark_watched", 2]], input);
    assert.equal(snapshot().episode_idx, 1);
    assert.equal(snapshot().ep_focus, input === "row" ? "row" : "mark_episode");
  }
});
