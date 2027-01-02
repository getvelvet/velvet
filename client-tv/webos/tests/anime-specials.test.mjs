// The Specials of an anime franchise, and files the Brain lists under a number of its own. The real
// core, shell and Brain adapters, in front of a Brain that answers as `/api/v1/works` does.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import ABI from "../../web-shell/js/abi_layout.js";
import coreHost from "../../web-shell/js/core-host.js";

const read = file => fs.readFileSync(new URL(file, import.meta.url));
const settle = async () => { for (let i = 0; i < 20; i++) await new Promise(resolve => setImmediate(resolve)); };
const FLAGS = "?inline_specials=1&split_specials=1";
const SPECIALS = "?scope=specials&from=1&limit=100";

const episode = (unit, title, rest) => ({ work_id: 7, unit, unit_kind: "episode", title, is_aired: true, ...rest });
const special = (work_id, unit, title, rest) => ({ work_id, unit, unit_kind: "special", title, is_aired: true, ...rest });
// Works 7 and 9 each have an S00E01, and so does the second show of work 7. Work 12 is no part of the page.
const specials = () => [special(7, 1, "Trailer"), special(7, 10001, "Other show"), special(9, 1, "Champion Road"), special(12, 4, "Elsewhere")];

function detail(extra) {
  const units = [episode(1, "One"), special(7, 1, "Trailer"), episode(1100, "Powers on a Different Level!"),
    episode(2005, "S02E05 · Lost"), episode(60015, "Episode 15 · Lost")];
  return {
    work_id: 7, active_work_id: 7, item: { id: "al:1", kind: "anime", title: "Ippo", overview: "" },
    spine: [{ work_id: 7, media_id: "al:1", label: "Season 1", entity_kind: "cour", episode_count: 2 },
      { work_id: 9, media_id: "al:5", label: "Season 2", entity_kind: "cour", episode_count: 1 }],
    units, total_units: units.length, specials_count: 4, ...extra,
  };
}

async function tv(routes) {
  const nodes = new Map();
  const node = tag => ({
    tag, children: [], style: {}, dataset: {}, hidden: true, classList: { toggle() {}, add() {}, remove() {} },
    appendChild(child) { child.parentElement = this; this.children.push(child); },
    removeChild(child) { this.children.splice(this.children.indexOf(child), 1); },
    get firstChild() { return this.children[0] || null; },
    addEventListener() {}, removeAttribute() {}, setAttribute() {},
  });
  const document = { ...node(), body: node(), createElement: node,
    getElementById(id) { if (!nodes.has(id)) nodes.set(id, node()); return nodes.get(id); } };
  const context = vm.createContext({ VELVET_ABI: ABI, URL, document, window: node(),
    localStorage: { getItem: () => null }, requestAnimationFrame: () => 1, setTimeout: () => 1, clearTimeout() {}, setInterval: () => 1, clearInterval() {} });
  for (const file of ["../js/platform.js", "../../web-shell/js/brain.js", "../../web-shell/js/player.js",
    "../../web-shell/js/source-rollback.js"]) vm.runInContext(read(file).toString(), context);
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").toString().replace("module.exports = {", `
    applyFrameBlock = applySnapshots = function () {};
    module.exports = { state, handleWsEvent, executeCommand, renderSeries, renderPlayback, loadPlaybackQueueForEpisode,
      playOrReclaim, applyWatchedChangedToPlaybackQueue, clearViewer, playerChanged, playbackEnded, diagnoseAndHandlePlaybackError,
  `), context);
  const { state, executeCommand, ...api } = context.module.exports;
  const brain = state.brain = new context.VelvetBrain.BrainClient();
  const requests = [], sent = [];
  brain.connected = true;
  brain.setViewer("");
  brain.requestRaw = async (url, opts) => {
    const path = url.replace("/api/v1/", "");
    if (opts && opts.body) {
      sent.push([path, JSON.parse(opts.body)]);
      const reply = routes[path];
      if (reply) return JSON.stringify(await reply(JSON.parse(opts.body)));
      // No answer, so neither a picker nor the player covers the list.
      return path === "streams/resolve" ? new Promise(() => {}) : "{}";
    }
    requests.push(path);
    const reply = routes[path];
    if (reply === undefined) throw Object.assign(new Error("No route: " + path), { status: 404 });
    return JSON.stringify(await (typeof reply === "function" ? reply() : reply));
  };
  // As the real one: a start replaces what plays, which reports where it was left.
  state.player = { active: false, video: {}, pause() {}, position: () => 0, stop() { this.active = false; },
    setYielded(yielded) { this.yielded = yielded; },
    start(opts) {
      if (this.active) this.onReplaced?.();
      Object.assign(this, { active: true, yielded: false, video: {} }, opts);
      return Promise.resolve();
    } };
  const host = state.core = new coreHost.CoreHost(ABI, { nowUnix: () => 1795984920, utcOffsetSecs: () => 0 });
  const wasm = ["../../web-shell/wasm/", "../../engine/zig-out/web/"].map(dir =>
    new URL(dir + "velvet_core.wasm", import.meta.url)).find(file => fs.existsSync(file));
  await host.loadFromBytes(fs.readFileSync(wasm), 0);

  const page = { ...api, executeCommand, state, brain, host, requests, sent, nodes,
    series: () => host.readSnapshot(1 << ABI.Region.series).series,
    tags: id => nodes.get(id).children.map(row => id === "tray-episodes" ? row.children.at(-1).textContent
      : row.children[1].children[0].textContent),
    async press(...keys) {
      const commands = [];
      for (const key of keys) {
        host.dpad(ABI.DpadAction[key], false);
        host.tick(1 / 60);
        for (const command of host.drainCommands()) {
          commands.push(command);
          if (!/^(load_feed|play_trailer)$/.test(command.cmd)) executeCommand(command);
        }
        await settle();
      }
      return commands;
    },
    async specials() { await page.press("left", "down", "down", "select"); },
    /** The player the shell runs, over a video that only says what it is told to. */
    realPlayer() {
      const on = {};
      const video = Object.assign(node(), { currentTime: 0, duration: 1200, paused: false, load() {}, play() {}, pause() {},
        addEventListener(name, fn) { (on[name] ||= []).push(fn); }, removeEventListener() {} });
      state.player = new context.VelvetStarfishPlayer({ video, brain, core: host, onStateChange: api.playerChanged,
        onPlaybackError: api.diagnoseAndHandlePlaybackError, onEnded: api.playbackEnded });
      return { video, emit: name => on[name].forEach(fn => fn()) };
    },
  };
  host.feed(ABI.FeedKind.home, JSON.stringify({ rails: [] }), 0);
  host.tick(1 / 60);
  // Drawer, TV Shows, the Trending wall: any shelf can hold an anime.
  const opened = await page.press("left", "down", "select", "right");
  const gen = opened.filter(c => c.cmd === "load_feed").at(-1).gen;
  host.feed(ABI.FeedKind.feed, JSON.stringify({ feed: "trending_tv", title: "Trending", section: "tv", page: 1, has_more: false,
    items: [{ id: "al:1", kind: "anime", title: "Ippo", overview: "", work_id: 7 }] }), gen * 2);
  await page.press("down", "select");
  requests.splice(0, requests.length, ...requests.filter(path => /^works/.test(path)));
  return page;
}

const routes = extra => ({ ["works/7" + FLAGS]: detail(), ["works/7/units" + SPECIALS]: () => ({ total: 4, units: specials() }), ...extra });

test("specials get a tab only when the Brain counts some", async () => {
  const page = await tv(routes());
  assert.deepEqual(page.requests, ["works/7" + FLAGS]);
  assert.deepEqual(page.series().seasons.map(s => [s.number, s.name]), [[1, "Season 1"], [2, "Season 2"], [0, "Specials"]]);
  assert.equal(page.series().can_mark_season, true);

  for (const specials_count of [0, undefined]) {
    const plain = await tv({ ["works/7" + FLAGS]: detail({ specials_count }) });
    assert.deepEqual(plain.series().seasons.map(s => s.number), [1, 2]);
    assert.equal(plain.series().active_season, 1);
  }
});

test("rows show SP1 and the real number, never the one the Brain made up", async () => {
  const page = await tv(routes());
  page.renderSeries(page.series());
  assert.deepEqual(page.tags("series-episodes"), ["E1", "SP1", "E1100", "", ""]);
  await page.specials();
  page.renderSeries(page.series());
  assert.deepEqual(page.tags("series-episodes"), ["SP1", "SP1", "SP1", "SP4"]);
  assert.equal(page.nodes.get("series-mark-season-chip").hidden, true);

  const tray = [[1, 1100, "Powers on a Different Level!"], [0, 10001, "Other show"], [1, 2005, "S02E05 · Lost"], [1, 60015, "Episode 15 · Lost"]];
  page.renderPlayback({ tray: { loaded_season: 1, seasons: [], episodes: tray.map(([season, episode, title]) => ({ season, episode, title })) } });
  assert.deepEqual(page.tags("tray-episodes"), ["E1100 · Powers on a Different Level!", "SP1 · Other show", "S02E05 · Lost", "Episode 15 · Lost"]);
});

test("every special plays and is marked as its own work, with its whole number", async () => {
  const page = await tv(routes());
  await page.specials();
  assert.deepEqual(page.requests, ["works/7" + FLAGS, "works/7/units" + SPECIALS]);
  const resolved = [];
  for (const [media_id, work_id, unit] of [["al:1", 7, 1], ["al:1", 7, 10001], ["al:5", 9, 1], ["work:12", 12, 4]]) {
    page.sent.length = 0;
    await page.press("select");
    await page.press("right", "select");
    const resolve = page.sent.find(([path]) => path === "streams/resolve")[1];
    resolved.push([resolve.media_id, resolve.work_id, resolve.season, resolve.episode, resolve.unit]);
    const mark = page.sent.find(([path]) => path === "watched")[1];
    assert.deepEqual([mark.media_id, mark.work_id, mark.scope, mark.season, mark.episode], [media_id, work_id, "episode", 0, unit]);
    await page.press("left", "down");
  }
  assert.deepEqual(resolved, [["al:1", 7, 0, 1, 1], ["al:1", 7, 0, 10001, 10001], ["al:5", 9, 0, 1, 1], ["work:12", 12, 0, 4, 4]]);
});

test("S00E01 between the episodes is not S01E01, and a file without a match keeps its unit", async () => {
  const page = await tv(routes());
  const played = [];
  for (let i = 0; i < 5; i++) {
    page.sent.length = 0;
    await page.press("select", "down");
    const { media_id, season, episode } = page.sent.find(([path]) => path === "streams/resolve")[1];
    played.push([media_id, season, episode]);
  }
  assert.deepEqual(played, [["al:1", 1, 1], ["al:1", 0, 1], ["al:1", 1, 1100], ["al:1", 1, 2005], ["al:1", 1, 60015]]);

  for (const [next_up, row] of [[{ work_id: 7, unit: 1, unit_kind: "special", season: 0, title: "Trailer" }, 1],
    [{ work_id: 7, unit: 1, unit_kind: "episode", title: "One" }, 0]]) {
    const other = await tv(routes({ ["works/7" + FLAGS]: detail({ next_up }) }));
    assert.equal(other.series().episode_idx, row);
  }
});

test("an anime with specials only opens on them, and can be tried again", async () => {
  const none = detail({ units: [], total_units: 0 });
  const page = await tv(routes({ ["works/7" + FLAGS]: none }));
  assert.equal(page.series().active_season, 0);
  assert.deepEqual(page.series().episodes.map(ep => [ep.season, ep.episode]), [[0, 1], [0, 10001], [0, 1], [0, 4]]);

  // A Brain that lists owned parts only has none to send. No empty season stands in for them.
  const bare = await tv(routes({ ["works/7" + FLAGS]: detail({ units: [], total_units: 0, spine: [],
    next_up: { work_id: 9, unit: 1, title: "Champion Road" } }) }));
  assert.deepEqual(bare.series().seasons.map(s => [s.number, s.name]), [[0, "Specials"]]);
  assert.deepEqual([bare.series().active_season, bare.series().episodes.length, bare.series().episode_idx], [0, 4, 2]);
  await bare.press("select");
  const asked = bare.sent.find(([path]) => path === "streams/resolve")[1];
  assert.deepEqual([asked.media_id, asked.work_id, asked.season, asked.episode], ["work:9", 9, 0, 1]);

  let fail = true;
  const retried = await tv(routes({ ["works/7" + FLAGS]: none, ["works/7/units" + SPECIALS]: () => {
    if (fail) throw new Error("offline");
    return { total: 4, units: specials() };
  } }));
  assert.equal(retried.series().failed, true);
  fail = false;
  await retried.press("select");
  assert.equal(retried.series().episodes.length, 4);
});

test("a long Specials list is read page by page", async () => {
  const all = Array.from({ length: 130 }, (_, i) => special(7, i + 1, "No. " + (i + 1)));
  const page = await tv(routes({
    ["works/7/units" + SPECIALS]: { total: 130, units: all.slice(0, 100) },
    "works/7/units?scope=specials&from=101&limit=100": { total: 130, units: all.slice(100) },
  }));
  await page.specials();
  assert.equal(page.series().episodes.length, 130);
});

test("a late Specials answer changes neither the season nor the viewer that came after", async () => {
  for (const leave of ["season", "viewer"]) {
    const pending = Promise.withResolvers();
    const page = await tv(routes({
      ["works/7/units" + SPECIALS]: () => pending.promise,
      ["works/9/units" + FLAGS + "&from=1&limit=100"]: { total: 1, units: [{ work_id: 9, unit: 1, unit_kind: "episode", title: "Two" }] },
    }));
    await page.specials();
    if (leave === "season") await page.press("left", "up", "select");
    else {
      page.clearViewer();
      page.brain.setViewer("profile:b");
      assert.equal(page.state.shownWork, null);
    }
    const before = JSON.stringify(page.series());
    pending.resolve({ total: 4, units: specials() });
    await settle();
    assert.equal(JSON.stringify(page.series()), before, leave);
  }
});

test("a special that was played is read again in the list that has it, and nothing else is", async () => {
  const list = specials();
  const page = await tv(routes({ ["works/7/units" + SPECIALS]: () => ({ total: 4, units: list }) }));
  await page.specials();
  const reads = page.requests.length;
  const stop = async (mediaId, season, episode) => {
    Object.assign(page.state.player, { mediaId, season, episode });
    await page.press();
    page.handleWsEvent({ type: "stop" });
    await settle();
    return page.requests.slice(reads).filter(path => /^works/.test(path)).length;
  };
  assert.equal(await stop("al:1", 1, 1), 0);
  assert.equal(await stop("al:77", 0, 1), 0);
  list[2] = { ...list[2], progress: { media_id: "al:5", season: 0, episode: 1, position_secs: 300, duration_secs: 1200, percent: 25, watched: false } };
  assert.equal(await stop("al:5", 0, 1), 1);
  assert.deepEqual(page.series().episodes.map(ep => ep.percent), [0, 0, 25, 0]);
  assert.equal(page.series().episode_idx, 2);
  // A season marked on another screen has nothing to do with this list.
  page.handleWsEvent({ type: "watched_changed", media_id: "al:1", work_id: 7, kind: "anime", scope: "season", season: 1, watched: true });
  await settle();
  assert.equal(page.requests.slice(reads).filter(path => /^works/.test(path)).length, 1);
});

// A Brain that finds and plays everything that is asked for.
function playable() {
  let plays = 0;
  const pick = { id: "one", cached: true, score: 900, direct_url: "https://cdn.example/one.mp4" };
  return { "streams/resolve": () => ({ auto_play: pick, candidates: [pick] }),
    "streams/play": () => ({ url: pick.direct_url, playback_id: "pb-" + ++plays }) };
}

test("a special left through the tray is read again when the player closes", async () => {
  const list = specials();
  const page = await tv(routes({ ...playable(), ["works/by-media/al%3A1" + FLAGS]: detail(),
    ["works/7/units" + SPECIALS]: () => ({ total: 4, units: list }) }));
  await page.specials();
  const play = async (season, episode, rest) => {
    page.executeCommand({ cmd: "play_media", media_id: "al:1", season, episode, season_is_spine: true, ...rest });
    await settle();
  };
  const listed = () => page.requests.filter(path => path === "works/7/units" + SPECIALS).length;
  await play(0, 1, { work_id: 9, display_season: 0 });
  assert.deepEqual([page.state.player.mediaId, page.state.player.season, page.state.player.workId], ["al:5", 0, 9]);

  // Its last report is still on its way when the player closes on the episode picked after it.
  const report = Promise.withResolvers();
  page.state.player.onReplaced = () => { page.brain.progressSettled = () => report.promise; };
  await play(1, 1);
  assert.deepEqual([page.state.player.mediaId, page.state.player.season], ["al:1", 1]);
  const before = listed();
  page.handleWsEvent({ type: "stop" });
  await settle();
  assert.equal(listed(), before);
  list[2] = { ...list[2], progress: { media_id: "al:5", season: 0, episode: 1, position_secs: 300, duration_secs: 1200, percent: 25, watched: false } };
  report.resolve();
  await settle();
  assert.equal(listed(), before + 1);
  assert.deepEqual(page.series().episodes.map(ep => ep.percent), [0, 0, 25, 0]);

  // The next play leaves nothing behind: an episode alone is not in this list.
  page.state.player.onReplaced = null;
  await play(1, 1);
  const after = listed();
  page.handleWsEvent({ type: "stop" });
  await settle();
  assert.equal(listed(), after);
});

test("a special left through the tray is read again when what was picked after it cannot play", async () => {
  // Code 3 ends in the player itself, code 2 after the shell has asked the Brain about the network.
  for (const code of [3, 2]) {
    const list = specials();
    const page = await tv(routes({ ...playable(), ["works/by-media/al%3A1" + FLAGS]: detail(),
      ["works/7/units" + SPECIALS]: () => ({ total: 4, units: list }) }));
    await page.specials();
    page.brain.baseUrl = "http://192.168.1.50:7420";
    page.brain.probeHealth = async () => ({ info: { wan: "online" } });
    const { video, emit } = page.realPlayer();
    const player = page.state.player;
    const listed = () => page.requests.filter(path => path === "works/7/units" + SPECIALS).length;
    const play = async (season, rest) => {
      page.executeCommand({ cmd: "play_media", media_id: "al:1", season, episode: 1, season_is_spine: true, ...rest });
      await settle();
      assert.deepEqual([player.active, player.season], [true, season]);
    };
    await play(0, { work_id: 9, display_season: 0 });
    const before = listed();
    await play(1);
    assert.equal(listed(), before, "the list waits behind the player");

    // The failed episode's last report is still on its way when the player closes.
    const report = Promise.withResolvers();
    page.brain.progressSettled = () => report.promise;
    video.error = { code };
    emit("error");
    await settle();
    assert.equal(player.active, false);
    assert.equal(listed(), before);
    list[2] = { ...list[2], progress: { media_id: "al:5", season: 0, episode: 1, position_secs: 300, duration_secs: 1200, percent: 25, watched: false } };
    report.resolve();
    await settle();
    assert.equal(listed(), before + 1, "code " + code);
    assert.deepEqual(page.series().episodes.map(ep => ep.percent), [0, 0, 25, 0]);
    assert.equal(page.state.staleShown, null);
  }
});

test("a special marked on another screen is read again in the list that has it, part of the page or not", async () => {
  const page = await tv(routes());
  await page.specials();
  const start = page.requests.length;
  const reads = () => page.requests.slice(start).filter(path => path === "works/7/units" + SPECIALS).length;
  const mark = async rest => {
    page.handleWsEvent({ type: "watched_changed", kind: "anime", scope: "episode", season: 0, watched: true, ...rest });
    await settle();
  };
  await mark({ media_id: "work:12", work_id: 12, episode: 9 });
  await mark({ media_id: "al:99", work_id: 99, episode: 4 });
  await mark({ media_id: "al:5", work_id: 9, season: 1, episode: 1 });
  assert.equal(reads(), 0);
  await mark({ media_id: "al:120", work_id: 12, episode: 4 });
  assert.equal(reads(), 1);
  await mark({ media_id: "al:5", episode: 1 });
  assert.equal(reads(), 2);

  // Behind the player it waits for the way back.
  Object.assign(page.state.player, { active: true, mediaId: "al:1", season: 1, episode: 1 });
  await mark({ media_id: "work:12", episode: 4 });
  assert.equal(reads(), 2);
  page.handleWsEvent({ type: "stop" });
  await settle();
  assert.equal(reads(), 3);
});

test("the answer to a mark repeats the work it was for", async () => {
  const page = await tv(routes({ watched: () => ({ ok: false }) }));
  await page.specials();
  await page.press("down", "down", "right");
  const replies = [];
  const feed = page.host.feed;
  page.host.feed = function (kind, json, gen) {
    if (kind === ABI.FeedKind.history_action) replies.push(JSON.parse(json));
    return feed.call(this, kind, json, gen);
  };
  await page.press("select");
  assert.deepEqual(replies.map(r => [r.action, r.ok, r.season, r.episode, r.work_id]), [["mark_watched", false, 0, 1, 9]]);
  // The core took it for its own mark, and put the badge back.
  assert.deepEqual(page.series().episodes.map(ep => ep.watched), [false, false, false, false]);
});

test("the season button follows the aired episodes of the season alone", async () => {
  const seen = { media_id: "al:1", season: 1, episode: 1, percent: 100, watched: true, position_secs: 0 };
  const label = async units => {
    const page = await tv(routes({ ["works/7" + FLAGS]: detail({ units, total_units: units.length }) }));
    page.renderSeries(page.series());
    return page.nodes.get("series-mark-season-chip").textContent;
  };
  const rest = [special(7, 1, "Trailer"), episode(3, "Three", { is_aired: false })];
  assert.equal(await label([episode(1, "One", { progress: seen }), ...rest]), "Season watched");
  assert.equal(await label([episode(1, "One"), ...rest]), "Mark season watched");
});

test("Play on a special another screen has asks for the special of the same work", async () => {
  const page = await tv(routes({ ...playable(), ["works/by-media/al%3A1" + FLAGS]: detail() }));
  const reclaimed = async () => {
    page.state.player.setYielded(true);
    page.sent.length = 0;
    page.playOrReclaim(false);
    await settle();
    const resolve = page.sent.find(([path]) => path === "streams/resolve")[1];
    return [resolve.media_id, resolve.work_id, resolve.season, resolve.episode, resolve.unit];
  };
  page.executeCommand({ cmd: "play_media", media_id: "al:1", season: 0, episode: 1, display_season: 0, work_id: 9, season_is_spine: true });
  await settle();
  // The tray's queue may be gone, or another play's.
  page.state.playbackQueueCtx = null;
  assert.deepEqual(await reclaimed(), ["al:5", 9, 0, 1, 1]);
  page.state.playbackQueueCtx = { playback_id: "other", current_work_id: 7 };
  assert.deepEqual(await reclaimed(), ["al:5", 9, 0, 1, 1]);

  // A play that did not name the work, as a phone's: the queue found it.
  Object.assign(page.state.player, { workId: 0, playbackId: "pb" });
  page.state.playbackQueueCtx = { playback_id: "pb", current_work_id: 9 };
  assert.deepEqual(await reclaimed(), ["al:5", 9, 0, 1, 1]);

  Object.assign(page.state.player, { mediaId: "al:1", season: 1, workId: 0 });
  assert.deepEqual(await reclaimed(), ["al:1", undefined, 1, 1, undefined]);
});

test("specials without a title are named as specials, and no made-up number is shown", async () => {
  const shows = { seasons: [{ season_number: 1, episode_count: 1 }, { season_number: 0, episode_count: 2 }], item: { id: "series:5", title: "Show" } };
  const rows = [{ season: 0, episode: 3 }, { season: 0, episode: 4 }];
  const page = await tv(routes({ ["works/by-media/al%3A1" + FLAGS]: detail(),
    "series/5?inline_specials=1": { ...shows, active_season: 0, episodes: rows },
    "series/6?inline_specials=1": { ...shows, active_season: 1, episodes: [{ season: 1, episode: 1, title: "One" }, { season: 1, episode: 60015 }] } }));
  page.state.player.active = true;
  const titles = async (...args) => {
    page.loadPlaybackQueueForEpisode(...args);
    await settle();
    return [page.state.playbackQueueCtx.episode_title, page.state.playbackQueueCtx.next_episode.title];
  };
  assert.deepEqual(await titles("series:5", 0, 3, "pb", null, 0), ["Special 3", "Special 4"]);
  assert.deepEqual(await titles("series:6", 1, 1, "pb", null), ["One", "Episode"]);
});

test("the Specials queue follows works, and a mark moves only the special of its own", async () => {
  const page = await tv(routes({ ["works/by-media/al%3A1" + FLAGS]: detail() }));
  page.state.player.active = true;
  page.loadPlaybackQueueForEpisode("al:1", 0, 10001, "pb", "al:1", 0);
  await settle();
  const queue = () => page.state.playbackQueueCtx;
  assert.deepEqual([queue().loaded_season, queue().container_season, queue().current_work_id, queue().episode_title], [0, 0, 7, "Other show"]);
  assert.deepEqual([queue().next_episode.season, queue().next_episode.episode, queue().next_episode.work_id], [0, 1, 9]);

  page.loadPlaybackQueueForEpisode("al:1", 0, 1, "pb", "al:5", 0);
  await settle();
  assert.deepEqual([queue().current_work_id, queue().episode_title], [9, "Champion Road"]);
  const watched = () => Array.from(queue().episodes, ep => !!(ep.progress && ep.progress.watched));
  const mark = { media_id: "al:1", work_id: 7, kind: "anime", watched: true };
  assert.equal(page.applyWatchedChangedToPlaybackQueue({ ...mark, scope: "season", season: 1 }), false);
  assert.equal(page.applyWatchedChangedToPlaybackQueue({ ...mark, scope: "episode", season: 1, episode: 1 }), false);
  assert.equal(page.applyWatchedChangedToPlaybackQueue({ ...mark, scope: "episode", season: 0, episode: 1 }), true);
  assert.deepEqual(watched(), [true, false, false, false]);

  // Among the episodes, S00E01 is followed by what the list has after it.
  page.loadPlaybackQueueForEpisode("al:1", 0, 1, "pb", "al:1", 1);
  await settle();
  assert.deepEqual([queue().loaded_season, queue().next_episode.season, queue().next_episode.episode], [1, 1, 1100]);
});
