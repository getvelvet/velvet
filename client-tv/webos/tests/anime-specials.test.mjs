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
    localStorage: { getItem: () => null }, requestAnimationFrame: () => 1, setTimeout: () => 1, clearTimeout() {} });
  for (const file of ["../js/platform.js", "../../web-shell/js/brain.js", "../../web-shell/js/player.js",
    "../../web-shell/js/source-rollback.js"]) vm.runInContext(read(file).toString(), context);
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").toString().replace("module.exports = {", `
    applyFrameBlock = applySnapshots = function () {};
    module.exports = { state, handleWsEvent, executeCommand, renderSeries, renderPlayback, loadPlaybackQueueForEpisode,
      applyWatchedChangedToPlaybackQueue, clearViewer,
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
      // No answer, so neither a picker nor the player covers the list.
      return path === "streams/resolve" ? new Promise(() => {}) : "{}";
    }
    requests.push(path);
    const reply = routes[path];
    if (reply === undefined) throw Object.assign(new Error("No route: " + path), { status: 404 });
    return JSON.stringify(await (typeof reply === "function" ? reply() : reply));
  };
  state.player = { active: false, stop() { this.active = false; } };
  const host = state.core = new coreHost.CoreHost(ABI, { nowUnix: () => 1795984920, utcOffsetSecs: () => 0 });
  const wasm = ["../../web-shell/wasm/", "../../engine/zig-out/web/"].map(dir =>
    new URL(dir + "velvet_core.wasm", import.meta.url)).find(file => fs.existsSync(file));
  await host.loadFromBytes(fs.readFileSync(wasm), 0);

  const page = { ...api, state, brain, host, requests, sent, nodes,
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
