import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";
import ABI from "../../web-shell/js/abi_layout.js";
import coreHost from "../../web-shell/js/core-host.js";

const read = file => fs.readFileSync(new URL(file, import.meta.url), "utf8");
const flush = () => new Promise(resolve => setImmediate(resolve));
const device = "LG / TV";
const address = "http://brain.test:7420";
const sam = "profile:9afcc002-d992-429c-a53c-ff3052520738";
const profiles = [
  { id: "household", name: "Everyone" }, { id: sam, name: "Sam", color: "bottle" },
  { id: "viewer:alex", name: "Alex" }, { id: "guest", name: "Guest" },
];
const roster = active_id => ({
  active_id, default_id: "household",
  profiles: profiles.map(p => ({ ...p, avatar: "lamp", color: p.color || "blue", source_matching: {} })),
});
const radar = { media_id: "series:42", mode: "season", season: 0, summary: "New episode ready", newly_ready: true };
const select = (profile_id, expected_profile_id = "household", stop_playback = false) =>
  ({ cmd: "select_profile", profile_id, expected_profile_id, stop_playback });
const deviceList = (profile_id, device_id = device) => ({
  type: "device_list", devices: [{ device_id, audience: profile_id ? { profile_id, kind: "viewer", name: "Sam" } : null }],
});
const response = (body, status = 200) => ({ ok: status < 400, status, text: async () => JSON.stringify(body) });

function element() {
  return {
    dataset: {}, style: {}, children: [], hidden: true, className: "", attributes: {},
    get firstChild() { return this.children[0]; },
    get classList() {
      const set = new Set(this.className.split(" "));
      const toggle = (key, on) => {
        if (on) set.add(key); else set.delete(key);
        this.className = [...set].join(" ");
      };
      return { toggle, add: k => toggle(k, true), remove: k => toggle(k, false), contains: k => set.has(k) };
    },
    querySelectorAll(cls) { return this.children.filter(child => child.className.split(" ").includes(cls.slice(1))); },
    querySelector(cls) { return this.querySelectorAll(cls)[0] ?? null; },
    getAttribute(k) { return Object.prototype.hasOwnProperty.call(this.attributes, k) ? this.attributes[k] : null; },
    setAttribute(k, v) { this.attributes[k] = v; },
    removeAttribute(k) { delete this.attributes[k]; if (k === "src") delete this.src; },
    appendChild(child) { child.parentElement = this; this.children.push(child); },
    removeChild(child) { this.children.splice(this.children.indexOf(child), 1); },
    addEventListener(name, cb) { this[name + "Handler"] = cb; },
    play() {}, pause() {}, load() {}, focus() {},
  };
}

// No Wasm or network. Use the actual adapters, a deterministic Brain, and only
// elements present in the shipped shell. The ABI integration check lives in core-and-captions.
function shell(active = "household", language, WebSocket) {
  const elements = new Map([...read("../../web-shell/index.html").matchAll(/\bid="([^"]+)"/g)].map(m => [m[1], element()]));
  const el = id => elements.get(id);
  const document = {
    ...element(), body: element(), documentElement: element(), createElement: element, createDocumentFragment: element, getElementById: el,
    createTextNode: textContent => ({ textContent }),
  };
  const storage = new Map(), calls = [], feeds = [], pointers = [], intervals = [], timers = new Map();
  let timerSeq = 0;
  const server = { active, id: "brain-one", route: () => null };
  const context = vm.createContext({
    VELVET_ABI: { ...ABI, FocusZone: { ...ABI.FocusZone, household: ABI.FocusZone.post_episode_actions + 1 } },
    URL, URLSearchParams, document, window: element(), WebSocket, AbortController, navigator: { language },
    requestAnimationFrame: () => 1,
    setTimeout(fn, ms) { const id = ++timerSeq; timers.set(id, { fn, ms }); return id; },
    clearTimeout(id) { timers.delete(id); },
    setInterval(fn) { intervals.push(fn); return intervals.length; }, clearInterval() {},
    localStorage: {
      getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value),
      removeItem: key => storage.delete(key),
    },
    async fetch(url, opts) {
      const { pathname, search, origin } = new URL(url);
      const path = pathname.replace(/^\/api\/v1\//, "");
      const req = { ...opts, path, search, origin, body: opts.body && JSON.parse(opts.body) };
      calls.push(req);
      const override = server.route(req);
      if (override) return override;
      switch (path) {
        case "profiles/select": server.active = req.body.profile_id; return response(roster(server.active));
        case "profiles": return response(roster(server.active));
        case "home": return response({ rails: [], owner: server.active });
        case "radar": return response({ items: server.active === "guest" ? [] : [{ ...radar, private_data: "omit" }] });
        case "playback/prefs": return response({ subtitle_lang: server.active === sam ? "ja" : "en" });
        case "discovery": return response({ categories: [] });
        case "streams/resolve": return response({ candidates: [], auto_play: { id: "s", cached: true, score: 9 } });
        default: return response({ ok: true });
      }
    },
  });
  vm.runInContext(read("../js/platform.js"), context);
  context.VelvetPlatform.setAudioOverride = value => storage.set("audio_override", value);
  for (const file of ["brain", "player", "source-rollback"]) vm.runInContext(read("../../web-shell/js/" + file + ".js"), context);
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").replace("module.exports = {", `
    module.exports = { state, connectBrain, handleWsEvent, executeCommand, bindInput, applyFrameBlock, applySnapshots, tryNextFallback,
      renderChrome, renderOverlays, renderPlayback, renderDetail, renderSeries, renderBrowse, renderHero, renderWall, renderHints, applyPosterSize,
  `), context);
  const api = context.module.exports;
  const { state } = api;
  const brain = state.brain = new context.VelvetBrain.BrainClient();
  brain.probeHealth = async () => ({ info: { brain_id: server.id } });
  brain.verifyIdentity = async () => ({ fingerprint: "mock-identity" });
  if (WebSocket) brain.onEvent = api.handleWsEvent;
  else brain.connectWs = () => {};
  state.deviceProfile = { device_id: device };
  const frame = {};
  state.core = {
    abi: ABI, u32: k => frame[k] || 0, f32: () => 0,
    setPlaybackMeta() {}, setPlaybackClock() {},
    pointer(...args) { pointers.push(args); return true; },
    feed(kind, raw, arg) {
      feeds.push({ kind, data: kind === ABI.FeedKind.search_query ? raw : JSON.parse(raw), ...(arg && { arg }) });
    },
    feedFailed(kind, arg) { feeds.push({ kind, failed: true, ...(arg && { arg }) }); },
  };
  const video = Object.assign(el("starfish-video"), { currentTime: 95, duration: 200, paused: false,
    videoWidth: 1920, videoHeight: 1080, play() { this.playingHandler(); } });
  const player = state.player = new context.VelvetStarfishPlayer({ brain, video, core: state.core });
  const actions = () => feeds.filter(f => f.kind === ABI.FeedKind.history_action).map(f => f.data);
  const start = async () => { await api.connectBrain(address); await flush(); };
  const requests = path => calls.filter(c => c.path === path);
  return { ...api, el, document, server, brain, frame, player, storage, calls, feeds, pointers, intervals, timers, actions, requests, start };
}

test("resolve this TV's viewer before loading personal data, and project only the engine fields", async () => {
  const { start, calls, server, requests, actions, player, state, executeCommand, handleWsEvent } = shell(sam);
  const pending = Promise.withResolvers();
  server.route = req => req.path === "profiles" && pending.promise;
  const connecting = start();
  await flush();
  executeCommand({ cmd: "load_home" });
  handleWsEvent({ type: "search_text", query: "film" });
  handleWsEvent({ type: "saved_changed", media_id: "movie:1", saved: true });
  await flush();
  assert.deepEqual(calls.map(c => c.path), ["devices/register", "profiles"]);
  assert.equal(requests("profiles")[0].search, "?device_id=LG%20%2F%20TV");
  pending.resolve(response(roster(sam)));
  await connecting;
  assert.deepEqual(actions(), [
    { action: "profiles", ok: true, profiles, active_id: sam, default_id: "household", reset: true },
    { action: "radar", ok: true, items: [radar] },
  ]);
  for (const path of ["home", "playback/prefs", "radar"]) {
    const [req] = requests(path);
    assert.equal(req.headers["X-Velvet-Device"], device);
    assert.equal(req.headers["X-Velvet-Profile"], sam);
    assert.equal(req.redirect, "error");
    assert.equal(req.cache, "no-store");
  }
  assert.equal(player.preferredSubLang, "ja");
  assert.equal(JSON.parse(state.lastHomeRaw).owner, sam);
});

test("a temporary viewer keeps the full household list and can use Radar after import", async () => {
  const active_id = "viewer:pat smith";
  const saved = Array.from({ length: 16 }, (_, i) => ({ id: "profile:" + (i + 1), name: "P" + (i + 1) }));
  const full = [profiles[0], ...saved, profiles.at(-1)];
  const { start, server, requests, brain, actions, executeCommand } = shell(active_id);
  server.route = req => req.path === "profiles" && response({ active_id, default_id: "profile:16", profiles: full });
  await start();
  assert.equal(brain.viewer.id, active_id);
  assert.equal(requests("home")[0].headers["X-Velvet-Profile"], active_id);
  assert.deepEqual(actions(), [{
    action: "profiles", ok: true, active_id, default_id: "profile:16", reset: true,
    profiles: [...full, { id: active_id, name: "pat smith" }],
  }]);
  await executeCommand({ cmd: "set_radar", media_id: "movie:7", mode: "copy" });
  assert.equal(requests("radar").length, 0);
  await executeCommand(select(sam, active_id));
  assert.equal(requests("profiles/select")[0].body.expected_profile_id, active_id);
  assert.equal(requests("radar")[0].headers["X-Velvet-Profile"], sam);
});

test("a legacy Unicode viewer only uses a header-safe ID for HTTP, including late progress", async () => {
  for (const [id, header] of [
    ["viewer:zoë", "utf8:viewer%3Azo%C3%AB"],
    ["viewer:夏 🌙", "utf8:viewer%3A%E5%A4%8F%20%F0%9F%8C%99"],
    ["viewer:pat%20smith", "viewer:pat%20smith"],
  ]) {
    const { start, brain, actions, requests, executeCommand, handleWsEvent } = shell(id);
    await start();
    const audience = brain.viewer;
    assert.equal(audience.id, id);
    assert.equal(requests("home")[0].headers["X-Velvet-Profile"], header);
    assert.deepEqual(actions()[0].profiles.at(-1), { id, name: id.slice("viewer:".length) });
    assert.equal(actions()[0].active_id, id);
    assert.equal(requests("radar").length, 0);
    handleWsEvent({ type: "saved_changed", viewer_id: id, media_id: "movie:7", saved: true });
    assert.equal(actions().at(-1).action, "external_saved");
    await executeCommand(select(sam, id));
    const [selection] = requests("profiles/select");
    assert.equal(selection.headers["X-Velvet-Profile"], header);
    assert.equal(selection.body.expected_profile_id, id);
    await brain.postProgress({ media_id: "movie:7", position_secs: 19 }, true, audience);
    const [progress] = requests("progress");
    assert.equal(progress.headers["X-Velvet-Profile"], header);
    assert.equal(progress.body.viewer_id, id);
  }
});

test("already listed temporary and unknown viewers stay scoped without gaining Radar", async () => {
  for (const active_id of ["viewer:alex", "other:alex"]) {
    const { start, server, requests, actions } = shell(active_id);
    const rows = profiles.map(p => p.id === "viewer:alex" ? { ...p, id: active_id } : p);
    server.route = req => req.path === "profiles" && response({ active_id, default_id: "household", profiles: rows });
    await start();
    assert.deepEqual(actions()[0].profiles, rows);
    assert.equal(requests("home")[0].headers["X-Velvet-Profile"], active_id);
    assert.equal(requests("radar").length, 0);
  }
});

test("invalid roster data keeps the shell and renderer unbound", async () => {
  const valid = roster(sam);
  for (const invalid of [
    { active_id: "profile:missing" }, { active_id: "viewer:" }, { active_id: "viewer:bad\nID" },
    { active_id: "viewer:zoë\u0085x" }, { active_id: "viewer:bad\u007f" }, { active_id: "viewer:\ud800" },
    { active_id: "viewer:" + "🌙".repeat(31) },
    { active_id: "profile:zoë", profiles: [...profiles, { id: "profile:zoë", name: "Zoë" }] },
    { profiles: [...profiles, profiles[0]] }, { profiles: [...profiles, { id: "x", name: "🎥".repeat(41) }] },
    { profiles: Array.from({ length: 19 }, (_, i) => ({ id: i ? "profile:" + i : sam, name: "X" })) },
  ]) {
    const { start, server, requests, brain, actions } = shell(sam);
    server.route = req => req.path === "profiles" && response({ ...valid, ...invalid });
    await start();
    assert.equal(brain.viewer.id, null);
    assert.equal(requests("home").length, 0);
    assert.equal(requests("radar").length, 0);
    assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, reset: true });
  }
});

test("a failed initial lookup never grants anonymous household access, and a retry can recover", async () => {
  const { start, calls, server, brain, requests, actions, executeCommand, handleWsEvent } = shell(sam);
  server.route = req => req.path === "profiles" && response({ error: "offline" }, 503);
  await start();
  assert.equal(brain.viewer.id, null);
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, reset: true });
  executeCommand({ cmd: "load_home" });
  handleWsEvent({ type: "search_text", query: "film" });
  handleWsEvent({ type: "saved_changed", media_id: "movie:1", saved: true });
  handleWsEvent({ type: "watch_progress", media_id: "movie:1", position_secs: 10 });
  await flush();
  assert.deepEqual(calls.map(c => c.path), ["devices/register", "profiles"]);
  assert.equal(brain.getIndexedMedia("movie:1"), null);
  assert.equal(actions().length, 1);
  server.route = () => null;
  await start();
  assert.equal(requests("home")[0].headers["X-Velvet-Profile"], sam);
});

test("only personal Brain API calls carry the viewer, even with caller-supplied headers", async () => {
  const { start, brain, calls } = shell(sam);
  await start();
  await brain.getServiceStatusRaw();
  assert.equal(calls.at(-1).headers["X-Velvet-Profile"], sam);
  assert.equal(calls.at(-1).headers["X-Velvet-Device"], device);
  for (const route of ["devices/register", "household/prefs", "wrestling/settings", "pairing", "ws/ticket", "artwork/poster/1", "subtitles/sync"]) {
    await brain.requestRaw("/api/v1/" + route);
    assert.equal(calls.at(-1).headers["X-Velvet-Profile"], undefined, route);
  }
  for (const url of ["https://outside.test/api/v1/home", "http://brain.test:8123/api/v1/radar", "//outside.test/subs"]) {
    await brain.requestRaw(url, { headers: { "x-Velvet-DEVICE": device, "X-velvet-profile": sam, "X-Test": "kept" } });
    assert.deepEqual({ ...calls.at(-1).headers }, { "X-Test": "kept" });
  }
  for (const route of ["discovery", "anime/discovery", "saved", "progress", "history/remove", "watched", "series/9", "feed/saved_tv", "works/1/units",
    "search", "recall", "media/movie:1", "connections/actor/2", "pins/1/clear", "streams/resolve", "streams/play", "playback/outcome"]) {
    await brain.requestRaw("/api/v1/" + route);
    assert.equal(calls.at(-1).headers["X-Velvet-Profile"], sam, route);
  }
});

test("playback conflict leaves the original viewer playing until Stop & switch succeeds", async () => {
  const { start, server, player, requests, brain, state, actions, executeCommand } = shell();
  await start();
  await player.start({ url: "https://video.test/fixture", mediaId: "series:42", season: 1, episode: 2, leaseId: "lease" });
  state.playbackQueueCtx = { series_id: "series:42" };
  state.workSpines["work:9"] = { 1: { media_id: "work:9" } };
  server.route = req => req.path === "profiles/select" && !req.body.stop_playback && response({ error: "playback_active" }, 409);
  await executeCommand(select(sam));
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, confirm_stop: true });
  assert.equal(player.active, true);
  assert.equal(brain.viewer.id, "household");
  await executeCommand(select(sam, "household", true));
  assert.deepEqual(requests("profiles/select").map(c => c.body), [false, true].map(stop_playback =>
    ({ profile_id: sam, expected_profile_id: "household", device_id: device, stop_playback })));
  assert.equal(player.active, false);
  assert.equal(requests("progress")[0].headers["X-Velvet-Profile"], "household");
  assert.equal(requests("streams/release")[0].headers["X-Velvet-Profile"], undefined);
  assert.equal(requests("streams/release")[0].headers["X-Velvet-Device"], device);
  assert.equal(brain.getIndexedMedia("series:42"), null);
  assert.equal(state.playbackQueueCtx, null);
  assert.deepEqual(Object.keys(state.workSpines), []);
  assert.equal(player.preferredSubLang, "ja");
  assert.equal(brain.viewer.id, sam);
  assert.equal(requests("home").length, 2);
  assert.deepEqual(actions().at(-2), { action: "profiles", ok: true, profiles, active_id: sam, default_id: "household" });
  assert.deepEqual(actions().at(-1), { action: "radar", ok: true, items: [radar] });
});

test("a roster refresh and telemetry during selection preserve the Stop and switch confirmation", async () => {
  const { start, server, handleWsEvent, player, brain, executeCommand, actions } = shell();
  await start();
  await player.start({ mediaId: "movie:9", url: "https://video.test/9" });
  const pending = Promise.withResolvers();
  server.route = req => req.path === "profiles/select" && pending.promise;
  const selecting = executeCommand(select(sam));
  handleWsEvent(deviceList(null));
  handleWsEvent({ type: "profiles_changed" });
  pending.resolve(response({ error: "playback_active" }, 409));
  await selecting;
  assert.equal(player.active, true);
  assert.equal(brain.viewer.id, "household");
  assert.equal(actions().filter(a => a.action === "profiles" && a.confirm_stop).length, 1);
});

test("profile_changed re-reads the TV, other failures never commit an optimistic selection", async () => {
  const { start, server, brain, actions, requests, executeCommand } = shell();
  await start();
  server.active = "viewer:alex";
  server.route = req => req.path === "profiles/select" && response({ error: "profile_changed" }, 409);
  await executeCommand(select(sam));
  assert.equal(requests("profiles").length, 2);
  assert.equal(brain.viewer.id, "viewer:alex");
  server.route = req => req.path === "profiles/select" && response({ error: "offline" }, 503);
  await executeCommand(select(sam, "viewer:alex"));
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false });
  assert.equal(brain.viewer.id, "viewer:alex");
  assert.equal(requests("home").length, 2);
});

test("a legacy Brain clears profile features and still loads Home without preflight-only headers", async () => {
  const { start, connectBrain, player, storage, brain, server, requests, actions, handleWsEvent } = shell(sam);
  storage.set("velvet_tv_prefs_v1", JSON.stringify({ sub_lang: "es" }));
  await start();
  assert.equal(player.preferredSubLang, "ja");
  server.id = "brain-two";
  server.route = req => req.path === "profiles" && response({ error: "not_found" }, 404);
  await connectBrain("http://other.test:7420");
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, reset: true });
  assert.equal(requests("radar").length, 1);
  assert.equal(requests("home").length, 2);
  assert.equal(brain.viewer.id, "");
  assert.equal(player.preferredSubLang, "es", "the legacy Brain uses the TV-local setting");
  for (const path of ["profiles", "home"]) {
    const req = requests(path).at(-1);
    assert.equal(req.origin, "http://other.test:7420");
    assert.equal(req.headers["X-Velvet-Profile"], undefined);
    assert.equal(req.headers["X-Velvet-Device"], undefined);
  }
  handleWsEvent(deviceList(null));
  assert.equal(requests("profiles").length, 2);
  await connectBrain("http://other.test:7420");
  assert.equal(requests("home").length, 3);
});

test("opening the drawer or player viewer picker sees a new phone profile without polling on redraws", async () => {
  const { start, server, requests, actions, applySnapshots, player } = shell();
  await start();
  const added = { id: "profile:added", name: "Lou" };
  server.route = req => req.path === "profiles" && response({ ...roster("household"), profiles: [...profiles, added] });
  const show = title => applySnapshots({ overlays: { choice: title ? { title, rows: [] } : null } });
  applySnapshots({ chrome: { drawer_open: true } });
  show("Who's watching?");
  await flush();
  assert.deepEqual(actions().at(-1).profiles, [...profiles, added]);
  show("Who's watching?");
  show("Stop and switch?");
  show(null);
  applySnapshots({ chrome: { drawer_open: false } });
  show("Radar");
  await flush();
  assert.equal(requests("profiles").length, 2);
  assert.equal(requests("home").length, 1);
  show(null);
  applySnapshots({ chrome: { drawer_open: true } });
  show("Who's watching?");
  await flush();
  assert.equal(requests("profiles").length, 3);

  show(null);
  applySnapshots({ chrome: { drawer_open: false } });
  await player.start({ mediaId: "movie:2", url: "https://video.test/2" });
  server.route = () => null;
  show("Who's watching?");
  show("Who's watching?");
  await flush();
  assert.equal(requests("profiles").length, 4);
  assert.deepEqual(actions().at(-1).profiles, profiles);
  assert.equal(player.active, true);
});

test("device-list changes refresh this TV's audience and ignore telemetry and other TVs", async () => {
  const { start, server, brain, requests, handleWsEvent, actions } = shell();
  await start();
  server.active = sam;
  handleWsEvent(deviceList(sam, "another-tv"));
  assert.equal(requests("profiles").length, 1);
  handleWsEvent(deviceList(sam));
  await flush();
  assert.equal(brain.viewer.id, sam);
  const heartbeat = deviceList(sam);
  heartbeat.devices[0].now_playing = { position_secs: 12 };
  handleWsEvent(heartbeat);
  assert.equal(requests("profiles").length, 2);
  const renamed = deviceList(sam);
  renamed.devices[0].audience.name = "New name";
  handleWsEvent(renamed);
  await flush();
  assert.equal(requests("profiles").length, 3);
  assert.equal(actions().at(-1).action, "profiles");
  assert.equal(requests("home").length, 2, "same viewer keeps their Home");
  server.active = "household";
  handleWsEvent(deviceList(null));
  await flush();
  assert.equal(brain.viewer.id, "household");
});

test("Saved, playback preferences, playhead and progress events use the top-level viewer_id", async () => {
  const { start, brain, player, requests, actions, handleWsEvent, executeCommand } = shell(sam);
  await start();
  const media_id = radar.media_id;
  const progress = { media_id, season: 1, episode: 3, position_secs: 57, viewer_id: sam };
  brain.indexEpisode(media_id, 1, 3, { position_secs: 5 });
  const events = [
    { type: "watch_progress", progress }, { type: "history_removed", media_id },
    { type: "watched_changed", media_id }, { type: "home_updated" },
    { type: "saved_changed", media_id, saved: true }, { type: "playback_prefs", subtitle_lang: "es" },
  ];
  for (const ev of events) {
    for (const viewer_id of ["viewer:alex", undefined]) handleWsEvent({ ...ev, viewer_id });
  }
  assert.equal(requests("home").length, 1);
  assert.equal(actions().length, 2);
  assert.equal(brain.getIndexedMedia(media_id).episodes[1][3].position_secs, 5);
  assert.equal(player.preferredSubLang, "ja");
  handleWsEvent({ ...events[0], viewer_id: sam });
  handleWsEvent({ ...events[4], viewer_id: sam });
  assert.equal(brain.getIndexedMedia(media_id).episodes[1][3].position_secs, 57);
  assert.deepEqual(actions().at(-1), { action: "external_saved", ok: true, media_id, saved: true });
  assert.equal(requests("home").length, 2);
  let paused = 0;
  Object.assign(player, { active: true, playbackId: "ours", mediaId: media_id, pause() { paused++; } });
  const moved = { type: "playhead_moved", prev_playback_id: "ours", playback_id: "theirs", media_id };
  handleWsEvent(moved);
  handleWsEvent({ ...moved, viewer_id: sam });
  assert.equal(paused, 1);
  await executeCommand(select("household", sam));
  handleWsEvent(events[4]);
  assert.equal(actions().at(-1).action, "external_saved");
});

test("Catch relinquishes the LG playhead before pause, Back and the next Play", async () => {
  for (const back of [false, true]) {
    const { start, server, brain, requests, player, handleWsEvent, executeCommand } = shell(sam);
    const unit = { media_id: "series:42", season: 1, episode: 2 };
    const progress = { ...unit, position_secs: 150, percent: 75 };
    await start();
    await player.start({ mediaId: unit.media_id, season: 1, episode: 2, playbackId: "ours",
      url: "https://video.test/tv", leaseId: "lease" });
    player.video.pause = () => { player.video.paused = true; player.video.pauseHandler(); };
    brain.indexEpisode(unit.media_id, 1, 2, { position_secs: 95, percent: 47.5 });
    const moved = { ...unit, type: "playhead_moved", viewer_id: sam, prev_playback_id: "ours",
      playback_id: "phone", owner_device: "phone", epoch: 2, position_secs: 112 };
    handleWsEvent({ ...moved, episode: 1 });
    assert.equal(player.video.paused, false);
    handleWsEvent(moved);
    assert.equal(player.yielded, true);
    assert.equal(player.video.paused, true);
    assert.equal(brain.getIndexedMedia(unit.media_id).episodes[1][2].position_secs, 112);
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
    handleWsEvent(moved); // A duplicate ownership event cannot rewind a newer position.
    server.route = req => req.path === "home" ?
      response({ rails: [{ id: "continue_watching_tv", items: [{ id: unit.media_id, progress }] }] }) :
      req.path === "streams/play" && response({ url: "https://video.test/tv2", playback_id: "returned" });
    if (back) {
      executeCommand({ cmd: "stop" });
      await flush();
      executeCommand({ cmd: "play_media", ...unit });
    } else handleWsEvent({ type: "playback_control", action: "play" });
    await flush();
    assert.equal(requests("progress").length, 0);
    assert.equal(requests("streams/release").length, 1);
    assert.equal(requests("streams/play")[0].body.start_secs, 150);
    assert.equal(player.playbackId, "returned");
    assert.equal(player.yielded, false);
  }
});

test("a film playing under its IMDb id yields to a takeover under its TMDb id, and the reverse", async () => {
  for (const [ours, theirs] of [["movie:tt0133093", "movie:603"], ["movie:603", "movie:tt0133093"]]) {
    const { start, player, handleWsEvent } = shell(sam);
    await start();
    await player.start({ mediaId: ours, playbackId: "ours", url: "https://video.test/tv" });
    player.video.pause = () => { player.video.paused = true; };
    const moved = { type: "playhead_moved", viewer_id: sam, media_id: theirs, playback_id: "den",
      prev_playback_id: "ours", owner_device: "den", epoch: 2, position_secs: 112 };
    handleWsEvent({ ...moved, prev_playback_id: "someone-else" });
    handleWsEvent({ ...moved, media_id: ours.slice(0, -1) + "9" });
    handleWsEvent({ ...moved, season: 1, episode: 1 });
    assert.equal(player.yielded, false, ours);
    handleWsEvent(moved);
    assert.equal(player.yielded, true, ours);
    assert.equal(player.video.paused, true, ours);
    // Undo names this play again.
    handleWsEvent({ ...moved, playback_id: "ours", prev_playback_id: "den", epoch: 3 });
    assert.equal(player.yielded, false, ours);
  }
});

test("a stale Home and episode detail cannot rewind the phone's Catch position used by the next Play", async () => {
  for (const order of ["in-flight", "after-event", "dated"]) {
    const { start, server, requests, player, brain, state, executeCommand, handleWsEvent } = shell(sam);
    const unit = { media_id: "series:42", season: 1, episode: 2 };
    const progress = { ...unit, position_secs: 150, percent: 75 };
    const old = { ...unit, position_secs: 65, percent: 32.5 };
    if (order === "dated") {
      progress.last_played = "2026-12-01T12:15:00Z";
      old.last_played = "2026-12-01T12:14:00Z";
    }
    const home = Promise.withResolvers();
    const detail = Promise.withResolvers();
    await start();
    server.route = req => req.path === "home" ? home.promise :
      req.path === "series/42" ? detail.promise : req.path === "streams/play" && response({ url: "https://video.test/again" });
    await player.start({ mediaId: unit.media_id, season: 1, episode: 2, playbackId: "ours", url: "https://video.test/tv" });
    const series = brain.getSeriesRaw(42);
    handleWsEvent({ type: "playhead_moved", ...unit, viewer_id: sam, prev_playback_id: "ours",
      playback_id: "phone", epoch: 2, position_secs: 95 });
    if (order === "in-flight") executeCommand({ cmd: "stop" });
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
    if (order !== "in-flight") executeCommand({ cmd: "stop" });
    home.resolve(response({ rails: [{ id: "continue_watching_tv", items: [{ id: unit.media_id, progress: old }] }] }));
    await flush();
    assert.equal(brain.getIndexedMedia(unit.media_id).episodes[1][2].position_secs, 150, order);
    assert.equal(JSON.parse(state.lastHomeRaw).rails[0].items[0].progress.position_secs, 150, order);
    detail.resolve(response({ item: { id: unit.media_id, title: "Show", progress: old },
      episodes: [{ ...unit, progress: old }, { ...unit, episode: 3, progress: { ...old, episode: 3 } }] }));
    assert.equal(JSON.parse(await series).episodes[0].progress.position_secs, 150, order);
    assert.equal(brain.getIndexedMedia(unit.media_id).episodes[1][3].position_secs, 65, "leave other episodes intact");
    executeCommand({ cmd: "play_media", ...unit });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 150, order);
  }
});

test("Newly Ready indexes its own bookmark alongside another season in Continue Watching", async () => {
  for (const [season, episode, expected] of [[1, 5, 800], [2, 2, 315], [2, 3, 0], [2, 2, 0]]) {
    const { start, server, requests, executeCommand, brain } = shell(sam);
    const id = "series:42";
    const item = { id, kind: "series", title: "Story" };
    const latest = { media_id: id, season: 1, episode: 5, position_secs: 800, percent: 50, last_played: "2026-03-01T14:00:00Z" };
    let followed = { ...latest, season: 2, episode: 2, position_secs: 315, percent: 20, last_played: "2026-03-01T13:00:00Z" };
    server.route = req => req.path === "home" ? response({ rails: [
      { id: "continue-tv", items: [{ ...item, progress: latest }] },
      { id: "newly_ready_tv", items: [{ ...item, up_next: { season: 2, episode: 2 }, progress: followed }] },
    ] }) : req.path === "streams/play" && response({ url: "https://video.test/play" });
    await start();
    assert.equal(brain.getIndexedMedia(id).episodes[2][2].position_secs, 315);
    if (episode === 2 && expected === 0) {
      // A fresh Home after this bookmark was cleared elsewhere.
      followed = null;
      await brain.getHomeRaw();
    }
    assert.equal(brain.getIndexedMedia(id).progress.position_secs, 800);
    executeCommand({ cmd: "play_media", media_id: id, season, episode });
    await flush();
    const play = requests("streams/play")[0].body;
    assert.deepEqual([play.season, play.episode, play.start_secs], [season, episode, expected]);
  }
});

test("a terminal update survives delayed Home before Back and a new Play", async () => {
  for (const terminal of ["watched", "reset", "watched_changed", "history_removed"]) {
    const { start, server, player, requests, executeCommand, handleWsEvent } = shell(sam);
    const unit = { media_id: "series:42", season: 1, episode: 2 };
    const progress = { ...unit, position_secs: 150, percent: 75 };
    const home = Promise.withResolvers();
    await start();
    server.route = req => req.path === "home" ? home.promise : req.path === "streams/play" && response({ url: "https://video.test/restart" });
    await player.start({ mediaId: unit.media_id, season: 1, episode: 2, playbackId: "ours", url: "https://video.test/tv" });
    handleWsEvent({ type: "playhead_moved", ...unit, viewer_id: sam, prev_playback_id: "ours",
      playback_id: "phone", epoch: 2, position_secs: 95 });
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
    executeCommand({ cmd: "stop" });
    if (terminal === "history_removed") handleWsEvent({ type: terminal, media_id: unit.media_id, viewer_id: sam });
    else if (terminal === "watched_changed") handleWsEvent({ type: terminal, ...unit, viewer_id: sam });
    else handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: { ...progress,
      position_secs: terminal === "watched" ? 200 : 0, percent: terminal === "watched" ? 100 : 0, watched: terminal === "watched" } });
    home.resolve(response({ rails: [{ id: "continue_watching_tv", items: [{ id: unit.media_id, progress }] }] }));
    await flush();
    executeCommand({ cmd: "play_media", ...unit });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 0, terminal);
  }
});

test("a missing phone receipt can be filled from Home, including on the next offline boot", async () => {
  for (const position_secs of [undefined, 95]) {
    const { start, server, player, storage, executeCommand, handleWsEvent, requests } = shell(sam);
    const unit = { media_id: "series:42", season: 1, episode: 2 };
    const progress = { ...unit, position_secs: 150, percent: 75 };
    await start();
    await player.start({ mediaId: unit.media_id, season: 1, episode: 2, playbackId: "ours", url: "https://video.test/tv" });
    handleWsEvent({ type: "playhead_moved", ...unit, viewer_id: sam, prev_playback_id: "ours",
      playback_id: "phone", epoch: 2, position_secs });
    server.route = req => req.path === "home" &&
      response({ rails: [{ id: "continue_watching_tv", items: [{ id: unit.media_id, progress }] }] });
    executeCommand({ cmd: "stop" });
    await flush();
    executeCommand({ cmd: "play_media", ...unit });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 150);
    const restarted = shell(sam);
    restarted.storage.set("velvet_home_cache_v2", storage.get("velvet_home_cache_v2"));
    restarted.server.route = req => req.path === "home" && response({}, 503);
    await restarted.start();
    restarted.executeCommand({ cmd: "play_media", ...unit });
    await flush();
    assert.equal(restarted.requests("streams/play")[0].body.start_secs, 150);
  }
});

test("history clear and Undo cover the same series under alternate title IDs and stay with the viewer", async () => {
  const { start, server, brain, executeCommand, handleWsEvent } = shell(sam);
  const unit = { media_id: "series:42", season: 1, episode: 2 };
  const progress = { ...unit, position_secs: 150, percent: 75 };
  const stale = { ...progress, position_secs: 65 };
  await start();
  server.route = req => req.path === "history/restore" ?
    response({ media_id: "tv:42", restored_rows: 1, latest_progress: progress }) :
    req.path === "home" && response({ rails: [{ id: "history_tv", items: [{ id: unit.media_id, progress: stale }] }] });
  handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
  handleWsEvent({ type: "history_removed", viewer_id: sam, media_id: "tv:42" });
  await flush();
  const position = () => brain.getIndexedMedia(unit.media_id).episodes?.[1]?.[2]?.position_secs;
  assert.equal(position(), undefined);
  await executeCommand({ cmd: "restore_history", removal_id: "undo" });
  await flush();
  assert.equal(position(), 150);
  await executeCommand(select("household", sam));
  await flush();
  assert.equal(position(), 65);
});

test("a newer intentional rewind wins over a late phone receipt and a later completion reclaims from the top", async () => {
  const { start, server, player, requests, brain, executeCommand, handleWsEvent } = shell(sam);
  const unit = { media_id: "movie:42" };
  const before = { ...unit, position_secs: 150, percent: 75, last_played: "2026-12-01T12:00:00Z" };
  const rewind = { ...unit, position_secs: 65, percent: 32.5, last_played: "2026-12-01T12:00:01Z" };
  await start();
  await player.start({ mediaId: unit.media_id, playbackId: "ours", url: "https://video.test/tv" });
  handleWsEvent({ type: "playhead_moved", ...unit, viewer_id: sam, prev_playback_id: "ours", playback_id: "phone", epoch: 2 });
  const receipt = progress => handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
  receipt(before);
  server.route = req => req.path === "home" &&
    response({ rails: [{ id: "continue_watching_movies", items: [{ id: unit.media_id, progress: rewind }] }] });
  await brain.getHomeRaw();
  receipt(before);
  assert.equal(brain.getIndexedMedia(unit.media_id).progress.position_secs, 65);
  receipt({ ...unit, position_secs: 200, percent: 100, watched: true, last_played: "2026-12-01T12:00:02Z" });
  await brain.getHomeRaw();
  executeCommand({ cmd: "playback_play" });
  await flush();
  assert.equal(requests("streams/play")[0].body.start_secs, 0);
});

function episodeReceipt(episode, overrides = {}) {
  return { media_id: "series:42", title: "Show", kind: "series", season: 1, episode, duration_secs: 1,
    position_secs: 1, percent: 100, watched: true, last_played: "2026-12-01T12:00:00.000Z", ...overrides };
}

function seasonRows(...progress) {
  return { media_id: "series:42", season: 1,
    episodes: progress.map((row, i) => ({ season: 1, episode: i + 1, title: "Episode " + (i + 1), progress: row })) };
}

test("Brain's watched_changed preserves the just-marked episode through a reload and an older season reply", async () => {
  const { start, brain, server, handleWsEvent, requests, executeCommand } = shell(sam);
  const pending = Promise.withResolvers();
  const marked = episodeReceipt(1);
  const path = "series/42/season/1";
  server.route = req => req.path === path && (requests(path).length === 1 ? pending.promise : response(seasonRows(marked)));
  await start();
  const old = brain.getSeasonRaw(42, 1);
  handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: marked });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: marked.media_id, kind: "series",
    scope: "episode", watched: true, season: 1, episode: 1, updated: 1 });
  assert.equal(brain.getIndexedMedia(marked.media_id).episodes[1][1]?.watched, true);
  await executeCommand({ cmd: "mark_watched", media_id: marked.media_id, season: 1, episode: 1, watched: true });
  assert.deepEqual(JSON.parse(await brain.getSeasonRaw(42, 1)).episodes[0].progress, marked);
  pending.resolve(response(seasonRows(null)));
  assert.deepEqual(JSON.parse(await old).episodes[0].progress, marked);
  assert.equal(brain.getIndexedMedia(marked.media_id).episodes[1][1]?.watched, true);
});

test("season unmark clears earlier episodes without disturbing other seasons, and a new season read can restore them", async () => {
  const { start, brain, server, handleWsEvent } = shell(sam);
  const media_id = "series:42";
  let rows = seasonRows(episodeReceipt(1), episodeReceipt(2));
  server.route = req => req.path === "series/42/season/1" && response(rows);
  await start();
  await brain.getSeasonRaw(42, 1);
  brain.indexEpisode(media_id, 2, 1, episodeReceipt(1, { season: 2 }));
  const progress = episodeReceipt(2, { duration_secs: null, position_secs: 0, percent: 0, watched: false,
    last_played: "2026-12-01T12:01:00.000Z" });
  handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id, kind: "series", scope: "season",
    watched: false, season: 1, episode: 2, updated: 2 });
  const episodes = () => brain.getIndexedMedia(media_id).episodes;
  assert.ok(!episodes()[1]?.[1]?.watched);
  assert.equal(episodes()[2][1].watched, true);
  rows = seasonRows(null, null);
  assert.deepEqual(JSON.parse(await brain.getSeasonRaw(42, 1)), rows);
  rows = seasonRows(episodeReceipt(1), episodeReceipt(2));
  assert.deepEqual(JSON.parse(await brain.getSeasonRaw(42, 1)), rows);
});

test("a local season POST finishing after its socket update keeps the mark until a fresh detail replaces it", async () => {
  const { start, brain, server, handleWsEvent } = shell(sam);
  const responseToPost = Promise.withResolvers();
  const media_id = "series:42";
  const mark = { media_id, kind: "series", scope: "season", watched: true, season: 1 };
  server.route = req => req.path === "watched" ? responseToPost.promise :
    req.path === "series/42/season/1" && response(seasonRows(null, null));
  await start();
  const post = brain.markWatched(mark);
  handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: episodeReceipt(2) });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, ...mark, episode: 2, updated: 2 });
  responseToPost.resolve(response({ ok: true, watched: true, updated: 2 }));
  await post;
  assert.equal(brain.getIndexedMedia(media_id).episodes[1]?.[2]?.watched, true);
  // A later unmark may have happened while the socket was disconnected.
  await brain.getSeasonRaw(42, 1);
  assert.equal(brain.getIndexedMedia(media_id).episodes[1][2], null);
});

test("Undo on another TV broadcasts just the latest episode and a fresh season restores all rows", async () => {
  const { start, brain, server, handleWsEvent, requests } = shell(sam);
  const rows = seasonRows(episodeReceipt(1), episodeReceipt(2));
  const pending = Promise.withResolvers();
  const path = "series/42/season/1";
  server.route = req => req.path === path && (requests(path).length === 2 ? pending.promise :
    requests(path).length === 3 ? response(seasonRows(null, null)) : response(rows));
  await start();
  await brain.getSeasonRaw(42, 1);
  handleWsEvent({ type: "history_removed", viewer_id: sam, media_id: "tv:42" });
  const removed = brain.getSeasonRaw(42, 1);
  await brain.getSeasonRaw(42, 1);
  handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: episodeReceipt(2) });
  assert.deepEqual(JSON.parse(await brain.getSeasonRaw(42, 1)), rows);
  pending.resolve(response(seasonRows(null, null)));
  assert.deepEqual(JSON.parse(await removed), rows);
  assert.equal(brain.getIndexedMedia("series:42").episodes[1][1].watched, true);
});

test("a normalized anime completion wins in either event order and across aliases when reclaiming after Catch", async () => {
  for (const alias of ["series:42", "anime:42", "tv:42"]) for (const order of ["socket first", "tray first", "receipt last"]) {
    const { start, brain, server, handleWsEvent, requests, executeCommand, player } = shell(sam);
    const partial = episodeReceipt(1, { media_id: alias, kind: "anime", duration_secs: 1200,
      position_secs: 1068, percent: 89, watched: false });
    const complete = { ...partial, media_id: "series:42", watched: true };
    server.route = req => req.path === "series/42/season/1" && response(seasonRows(complete));
    await start();
    await player.start({ mediaId: alias, season: 1, episode: 1, playbackId: "tv", url: "https://video.test/anime" });
    const moved = { type: "playhead_moved", viewer_id: sam, media_id: alias, season: 1, episode: 1,
      prev_playback_id: "tv", playback_id: "phone", epoch: 2, position_secs: 1044 };
    const receipt = { type: "watch_progress", viewer_id: sam, progress: partial };
    if (order !== "tray first") handleWsEvent(moved);
    if (order === "socket first") handleWsEvent(receipt);
    assert.equal(JSON.parse(await brain.getSeasonRaw(42, 1)).episodes[0].progress.watched, true);
    if (order === "tray first") handleWsEvent(moved);
    if (order !== "socket first") handleWsEvent(receipt);
    executeCommand({ cmd: "playback_play" });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 0, alias + " " + order);
    for (const id of ["series:42", "anime:42", "tv:42"]) {
      assert.equal(brain.getIndexedMedia(id).episodes[1][1].watched, true);
    }
    handleWsEvent({ ...receipt, progress: { ...partial, last_played: "2026-12-02T12:00:00Z",
      position_secs: 60, percent: 5 } });
    assert.equal(brain.getIndexedMedia("series:42").episodes[1][1].position_secs, 60);
  }
});

test("a confirmed local rewatch can resume before the socket echoes its new receipt", async () => {
  for (const id of ["series:42", "tv:42", "anime:42", "movie:42"]) {
    const { start, brain, server, handleWsEvent, executeCommand, requests } = shell(sam);
    const unit = id.startsWith("movie") ? { media_id: id } : { media_id: id, season: 1, episode: 1 };
    await start();
    server.route = req => req.path === "progress" && response({ applied: true });
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: { ...unit, position_secs: 1068,
      duration_secs: 1200, watched: true, last_played: "2026-12-01T12:00:00Z" } });
    await brain.postProgress({ ...unit, playback_id: "rewatch", position_secs: 315, percent: 26, watched: false });
    executeCommand({ cmd: "play_media", ...unit });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 315, id);
  }
});

for (const homeFirst of [true, false]) for (const dated of [false, true]) {
  test(`Stop during a rewatch keeps the accepted bookmark (${homeFirst ? "Home" : "POST"} first, ${dated ? "dated" : "legacy"} reply)`, async () => {
    const aliases = ["anime:42", "series:42", "tv:42"];
    for (const id of [...aliases, "movie:42"]) for (const homeId of id === "movie:42" ? [id] : aliases) {
      const { start, brain, server, player, handleWsEvent, executeCommand, requests } = shell(sam);
      const movie = id === "movie:42";
      const unit = { media_id: id, season: movie ? null : 1, episode: movie ? null : 1 };
      const old = episodeReceipt(1, { ...unit, kind: movie ? "movie" : "anime", duration_secs: 1200,
        position_secs: 1068, percent: 89, watched: movie });
      const complete = { ...old, media_id: homeId, watched: true };
      const home = Promise.withResolvers(), stop = Promise.withResolvers();
      await start();
      await player.start({ mediaId: id, kind: old.kind, season: unit.season, episode: unit.episode,
        playbackId: "rewatch", url: "https://video.test/rewatch" });
      server.route = req => req.path === "progress" ? stop.promise : req.path === "home" ? home.promise :
        req.path === "series/42/season/1" && response(seasonRows(complete));
      handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: old });
      if (!movie) await brain.getSeasonRaw(42, 1); // Anime normalizes the same 89% receipt to watched.
      const bookmark = () => movie ? brain.getIndexedMedia(id).progress : brain.getIndexedMedia(homeId).episodes[1][1];
      assert.equal(bookmark().watched, true);
      player.video.duration = 1200;
      player.video.currentTime = 315;
      const homes = requests("home").length;
      executeCommand({ cmd: "stop" });
      await flush();
      assert.equal(requests("progress")[0].body.playback_stopped, true);
      assert.equal(requests("home").length, homes + 1, "Stop refreshes Home before the POST settles");
      const resolveHome = () => home.resolve(response({ rails: [{ id: "history", items: [{ id: homeId, progress: complete }] }] }));
      const receipt_at = dated ? "2026-12-01T12:01:00Z" : undefined;
      const accept = () => stop.resolve(response({ applied: true, receipt_at }));
      if (homeFirst) resolveHome(); else accept();
      await flush();
      if (homeFirst && !movie) await brain.getSeasonRaw(42, 1);
      if (homeFirst) accept(); else resolveHome();
      await flush();
      assert.equal(bookmark().position_secs, 315, id + " via " + homeId);
      assert.equal(bookmark().last_played, receipt_at, "never publish the TV clock or the previous completion's time");
      if (!movie) assert.equal(JSON.parse(await brain.getSeasonRaw(42, 1)).episodes[0].progress.position_secs, 315);
      executeCommand({ cmd: "play_media", ...unit });
      await flush();
      assert.equal(requests("streams/play")[0].body.start_secs, 315, id + " via " + homeId);
      assert.equal(JSON.parse(brain.getCachedHome()).rails[0].items[0].progress.position_secs, 315);
    }
  });
}

function socketShell() {
  return shell(sam, undefined, class { readyState = 1; send() {} close() {} });
}

async function retrySocket({ brain, timers }) {
  timers.get(brain._wsTimer).fn();
  await flush();
  brain.ws.onopen();
  assert.equal(brain.wsConnected, true);
}

for (const surface of ["season", "Home movie card", "movie detail"]) {
  test(`after socket retry, a fresh ${surface} clears an accepted Stop without reviving older reads`, async () => {
    for (const homeFirst of [true, false]) {
      const tv = socketShell();
      const { start, brain, server, player, executeCommand, requests, feeds } = tv;
      const movie = surface !== "season";
      const unit = movie ? { media_id: "movie:42", season: null, episode: null } :
        { media_id: "anime:42", season: 1, episode: 1 };
      const id = movie ? unit.media_id : "tv:42";
      const complete = episodeReceipt(1, { ...unit, media_id: id, kind: movie ? "movie" : "anime",
        duration_secs: 1200, position_secs: 1068, percent: 89 });
      const card = progress => ({ id, kind: complete.kind, title: "Rewatch", progress });
      const home = progress => ({ rails: [{ id: movie ? "warm-movies" : "warm-anime", items: [card(progress)] }] });
      const detail = progress => movie ? card(progress) : seasonRows(progress, episodeReceipt(2));
      const read = () => movie ? brain.getMedia(id).then(item => item.progress) :
        brain.getSeasonRaw(42, 1).then(raw => JSON.parse(raw).episodes[0].progress);
      const bookmark = () => movie ? brain.getIndexedMedia(id).progress : brain.getIndexedMedia(id).episodes[1][1];
      const stop = Promise.withResolvers(), refresh = Promise.withResolvers();
      let snapshot = response(detail(complete)), rails = response(home(complete));
      server.route = req => req.path === "progress" ? stop.promise : req.path === "home" ? rails :
        req.path === "search" ? response({ items: [card(null)] }) :
        req.path === (movie ? "media/movie%3A42" : "series/42/season/1") && snapshot;
      await start();
      brain.ws.onopen();
      const viewer = brain.viewer;
      assert.equal((await read()).watched, true);
      brain.ws.onclose();
      await player.start({ mediaId: unit.media_id, kind: complete.kind, season: unit.season, episode: unit.episode,
        playbackId: "rewatch", url: "https://video.test/rewatch" });
      player.video.duration = 1200;
      player.video.currentTime = 315;
      rails = refresh.promise;
      executeCommand({ cmd: "stop" });
      const receipt_at = "2026-12-01T12:01:00Z";
      const accept = () => stop.resolve(response({ applied: true, receipt_at }));
      // This Home request started alongside the POST. Its null cannot be a later removal.
      const staleHome = () => refresh.resolve(response(home(null)));
      if (homeFirst) staleHome(); else accept();
      await flush();
      if (homeFirst) accept(); else staleHome();
      await flush();
      assert.equal(requests("progress")[0].body.position_secs, 315);
      if (movie) assert.equal(JSON.parse(brain.getCachedHome()).rails[0].items[0].progress.position_secs, 315);
      assert.equal(bookmark().position_secs, 315);

      const old = Promise.withResolvers(), empty = Promise.withResolvers();
      snapshot = empty.promise;
      const beforeRetry = read();
      snapshot = old.promise;
      const delayed = read();
      await retrySocket(tv);
      assert.equal(brain.viewer, viewer);
      empty.resolve(response(detail(null)));
      assert.equal((await beforeRetry).position_secs, 315, "a request already in flight on reconnect cannot clear");
      await brain.searchRaw("Rewatch");
      assert.equal(bookmark().position_secs, 315, "a search card is not an authoritative history read");
      // The other screen removed history during the gap. No history_removed event reaches us.
      snapshot = response(detail(null));
      if (surface === "movie detail") assert.equal(await read(), null);
      else {
        rails = response(home(null));
        executeCommand(movie ? { cmd: "load_home" } : { cmd: "load_season", tmdb_id: 42, season: 1 });
        await flush();
        const payload = feeds.findLast(f => f.kind === (movie ? ABI.FeedKind.home : ABI.FeedKind.series)).data;
        assert.equal(movie ? payload.rails[0].items[0].progress : payload.episodes[0].progress, null);
      }
      old.resolve(response(detail({ ...complete, watched: false, position_secs: 315, last_played: receipt_at })));
      assert.equal(await delayed, null);
      const cached = JSON.parse(brain.getCachedHome());
      assert.ok(!cached || cached.rails[0].items[0].progress === null);
      assert.equal(bookmark(), null);
      if (!movie) assert.equal(brain.getIndexedMedia("series:42").episodes[1][2].watched, true);
      assert.equal(await read(), null);
      executeCommand({ cmd: "play_media", ...unit });
      await flush();
      assert.equal(requests("streams/play")[0].body.start_secs, 0);
    }
  });
}

for (const movie of [false, true]) for (const [delayed, legacy] of [
  ["Stop receipt"], ["Stop receipt", true], ["Undo receipt"], ["detail read"], ["detail read", true],
]) {
  for (const clearFirst of [false, true]) {
    const surface = movie ? "movie Home" : "season";
    const order = clearFirst ? "after" : "before";
    test(`reconnect clears ${surface} with ${delayed} ${order} the clear${legacy ? " (legacy Brain)" : ""}`, async () => {
      const tv = socketShell();
      const { start, brain, server, player, executeCommand, requests, feeds, actions } = tv;
      const unit = movie ? { media_id: "movie:42", season: null, episode: null } :
        { media_id: "anime:42", season: 1, episode: 1 };
      const id = movie ? unit.media_id : "tv:42";
      const undo = delayed === "Undo receipt", olderRead = delayed === "detail read";
      const position = undo ? 540 : 315;
      const progress = episodeReceipt(1, { ...unit, media_id: id, kind: movie ? "movie" : "anime",
        duration_secs: 1200, position_secs: position, percent: position / 12, watched: false });
      const ack = undo ? { media_id: id, restored_rows: 1, latest_progress: progress } :
        { applied: true, receipt_at: legacy ? undefined : "2026-12-01T12:00:00Z" };
      const old = Promise.withResolvers(), fresh = Promise.withResolvers();
      const path = movie ? "media/movie%3A42" : "series/42/season/1";
      let snapshot;
      server.route = req => req.path === "progress" ? (olderRead ? response(ack) : old.promise) :
        req.path === "history/restore" ? old.promise : (req.path === path || req.path === "home") && snapshot;
      await start();
      brain.ws.onopen();
      const emit = event => brain.ws.onmessage({ data: JSON.stringify({ viewer_id: sam, ...event }) });
      if (undo) {
        emit({ type: "history_removed", media_id: unit.media_id });
        executeCommand({ cmd: "restore_history", removal_id: "undo" });
      } else {
        await player.start({ mediaId: unit.media_id, season: unit.season, episode: unit.episode,
          kind: progress.kind, playbackId: "rewatch", url: "https://video.test/rewatch" });
        player.video.duration = 1200;
        player.video.currentTime = position;
        executeCommand({ cmd: "stop" });
        assert.equal(requests("progress")[0].body.playback_stopped, true);
      }
      // Brain can broadcast a committed row well before the HTTP reply arrives.
      if (!olderRead) emit({ type: "watch_progress", progress });
      await flush();
      const bookmark = () => movie ? brain.getIndexedMedia(id).progress : brain.getIndexedMedia("series:42").episodes[1][1];
      assert.equal(bookmark().position_secs, position);
      let prior, delayedBody = ack;
      if (olderRead) {
        snapshot = old.promise;
        prior = movie ? brain.getMedia(id).then(card => card.progress) :
          brain.getSeasonRaw(42, 1).then(raw => JSON.parse(raw).episodes[0].progress);
        const newer = { ...progress, position_secs: 405, percent: 33.75, last_played: "2026-12-01T12:01:00Z" };
        delayedBody = movie ? { id, progress: newer } : seasonRows(newer);
      }
      brain.ws.onclose(); // History is removed elsewhere while this TV misses broadcasts.
      await retrySocket(tv);
      snapshot = fresh.promise;
      executeCommand(movie ? { cmd: "load_home" } : { cmd: "load_season", tmdb_id: 42, season: 1 });
      const finishOld = () => old.resolve(response(delayedBody));
      const clear = () => fresh.resolve(response(movie ?
        { rails: [{ id: "warm-movies", items: [{ id, progress: null }] }] } : seasonRows(null)));
      if (clearFirst) clear(); else finishOld();
      await flush();
      if (clearFirst) finishOld(); else clear();
      await flush();
      executeCommand({ cmd: "play_media", ...unit });
      await flush();
      assert.equal(requests("streams/play")[0].body.start_secs, 0);
      assert.equal(bookmark(), null);
      const payload = feeds.findLast(f => f.kind === (movie ? ABI.FeedKind.home : ABI.FeedKind.series)).data;
      assert.equal(movie ? payload.rails[0].items[0].progress : payload.episodes[0].progress, null);
      if (movie) assert.equal(JSON.parse(brain.getCachedHome()).rails[0].items[0].progress, null);
      if (olderRead) assert.equal((await prior)?.position_secs, clearFirst ? undefined : 405);
      if (undo) assert.equal(actions().find(a => a.action === "restore").ok, !clearFirst);
    });
  }
}

for (const offline of [true, false]) for (const homeFirst of [true, false]) {
  test(`a new Stop ${offline ? "during" : "after"} retry survives overlapping Home (${homeFirst ? "Home" : "Stop"} first)`, async () => {
    for (const receipt_at of [undefined, "2026-12-01T12:01:00.123457Z"]) {
      const tv = socketShell();
      const { start, brain, server, executeCommand, requests } = tv;
      const id = "movie:42";
      const stop = Promise.withResolvers(), home = Promise.withResolvers();
      const rails = card => response({ rails: [{ id: "warm-movies", items: [card] }] });
      await start();
      brain.ws.onopen();
      const progress = { media_id: id, position_secs: 315, last_played: "2026-12-01T12:01:00.123455Z" };
      brain.ws.onmessage({ data: JSON.stringify({ type: "watch_progress", viewer_id: sam, progress }) });
      await flush();
      brain.ws.onclose();
      if (!offline) await retrySocket(tv);
      // A dated Stop can outrank an intervening seek. A legacy Stop can
      // replace its original row even if a later read confirms that row.
      const prior = receipt_at ? { ...progress, position_secs: 405, last_played: "2026-12-01T12:01:00.123456Z" } : progress;
      server.route = req => req.path === "progress" ? stop.promise : req.path === "home" ? home.promise :
        req.path === "media/movie%3A42" && response({ id, progress: prior });
      const write = brain.postProgress({ media_id: id, position_secs: 98, playback_stopped: true, playback_id: "new" });
      await brain.getMedia(id);
      if (offline) await retrySocket(tv);
      const read = brain.getHomeRaw();
      const accept = async () => { stop.resolve(response({ applied: true, receipt_at })); await write; };
      const stale = async () => { home.resolve(rails({ id, progress: null })); await read; };
      if (homeFirst) { await stale(); await accept(); } else { await accept(); await stale(); }
      server.route = req => req.path === "home" && rails({ id, title: "No progress field" });
      await brain.getHomeRaw();
      executeCommand({ cmd: "play_media", media_id: id });
      await flush();
      assert.equal(requests("streams/play")[0].body.start_secs, 98);
    }
  });
}

test("a detail started before Stop can show a newer seek without reviving the Stop after a clear", async () => {
  const tv = socketShell();
  const { brain, server, start } = tv;
  const id = "movie:42";
  const detail = Promise.withResolvers(), stop = Promise.withResolvers();
  const progress = { media_id: id, position_secs: 315, last_played: "2026-12-01T12:01:00Z" };
  server.route = req => req.path === "progress" ? stop.promise : req.path === "media/movie%3A42" && detail.promise;
  await start();
  brain.ws.onopen();
  const prior = brain.getMedia(id);
  const post = brain.postProgress({ ...progress, playback_id: "tv", playback_stopped: true });
  brain.ws.onmessage({ data: JSON.stringify({ type: "watch_progress", viewer_id: sam, progress }) });
  brain.ws.onclose();
  await retrySocket(tv);
  detail.resolve(response({ id, progress: { ...progress, position_secs: 405, last_played: "2026-12-01T12:02:00Z" } }));
  assert.equal((await prior).progress.position_secs, 405);
  server.route = req => req.path === "media/movie%3A42" && response({ id, progress: null });
  assert.equal((await brain.getMedia(id)).progress, null);
  stop.resolve(response({ applied: true, receipt_at: progress.last_played }));
  await post;
  assert.equal(brain.getIndexedMedia(id).progress, null);
});

test("a repeated season read confirms the bookmark or clear ahead of older conflicting reads", async () => {
  // A season can normalize the same Brain timestamp to watched while
  // another view reports it unwatched. Either view confirms the receipt.
  for (const [cleared, first, second] of [[true], [false, false, false], [false, false, true], [false, true, false]]) {
    const { start, brain, server } = shell(sam);
    const progress = episodeReceipt(1, { duration_secs: 1200, position_secs: 315, percent: 26.25, watched: false });
    const view = watched => cleared ? null : { ...progress, watched };
    const kept = cleared ? null : view(first || second);
    const old = Promise.withResolvers();
    let snapshot = response(seasonRows(view(first)));
    server.route = req => req.path === "progress" ? response({ applied: true, receipt_at: progress.last_played }) :
      req.path === "series/42/season/1" && snapshot;
    const read = () => brain.getSeasonRaw(42, 1).then(raw => JSON.parse(raw).episodes[0].progress);
    await start();
    await brain.postProgress({ ...progress, playback_id: "tv" });
    assert.deepEqual(await read(), view(first));
    snapshot = old.promise;
    const pending = read();
    snapshot = response(seasonRows(view(second)));
    assert.deepEqual(await read(), kept, "the same timestamp keeps its watched normalization");
    old.resolve(response(seasonRows(cleared ? progress : null)));
    assert.deepEqual(await pending, kept);
  }
});

for (const restore of ["Undo", "season refresh"]) {
  test(`a missed clear protects a later ${restore} and rewatch from older replies`, async () => {
    const { start, brain, server, executeCommand, requests } = shell(sam);
    const restored = episodeReceipt(1, { duration_secs: 1200, position_secs: 54, percent: 4.5, watched: false });
    const old = { ...restored, position_secs: 315, last_played: "2026-12-01T12:01:00Z" };
    const stale = Promise.withResolvers(), removed = Promise.withResolvers();
    let snapshot = stale.promise;
    let receipt_at = old.last_played;
    server.route = req => req.path === "progress" ? response({ applied: true, receipt_at }) :
      req.path === "history/restore" ? response({ media_id: "tv:42", restored_rows: 1, latest_progress: restored }) :
      req.path === "series/42/season/1" && snapshot;
    await start();
    const post = position_secs => brain.postProgress({ ...restored, media_id: "anime:42", position_secs, playback_id: "tv" });
    const season = () => brain.getSeasonRaw(42, 1).then(raw => JSON.parse(raw).episodes[0].progress);
    await post(315);
    const beforeClear = season();
    snapshot = response(seasonRows(null));
    assert.equal(await season(), null);
    snapshot = removed.promise;
    const beforeRestore = season();
    if (restore === "Undo") await executeCommand({ cmd: "restore_history", removal_id: "undo" });
    else {
      snapshot = response(seasonRows(restored));
      assert.equal((await season()).position_secs, 54);
    }
    stale.resolve(response(seasonRows(old)));
    assert.equal((await beforeClear).position_secs, 54, "the previous receipt must stay retired");
    removed.resolve(response(seasonRows(null)));
    assert.equal((await beforeRestore).position_secs, 54);
    receipt_at = "2026-12-01T12:02:00Z";
    await post(98);
    executeCommand({ cmd: "play_media", media_id: "tv:42", season: 1, episode: 1 });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 98);
  });
}

test("a fresh film unit clears its native movie bookmark without affecting another part", async () => {
  const { start, brain, server, executeCommand, requests } = shell(sam);
  const spine = [{ work_id: 41, media_id: "al:123" }, { work_id: 81, media_id: "al:789", entity_kind: "movie" }];
  const episode = episodeReceipt(1, { media_id: "al:123", kind: "anime" });
  server.route = req => req.path === "works/41" ? response({ work_id: 41, active_work_id: 41,
    item: { id: "al:123", kind: "anime" }, spine, units: [{ unit: 1, progress: episode }] }) :
    req.path === "works/81/units" ? response({ total: 1, units: [{ unit: 1 }] }) :
    req.path === "progress" && response({ applied: true, receipt_at: "2026-12-01T12:01:00Z" });
  await start();
  executeCommand({ cmd: "load_work", media_id: "al:123", work_id: 41 });
  await flush();
  await brain.postProgress({ media_id: "al:789", kind: "movie", position_secs: 315, playback_id: "film" });
  assert.equal(brain.getIndexedMedia("work:81").progress.position_secs, 315);
  executeCommand({ cmd: "load_work_season", media_id: "al:123", season: 2, work_id: 81 });
  await flush();
  assert.equal(brain.getIndexedMedia("al:789").progress, null);
  assert.equal(brain.getIndexedMedia("al:123").episodes[1][1].watched, true);
  executeCommand({ cmd: "play_media", media_id: "al:123", season: 2, episode: 1, season_is_spine: true });
  await flush();
  assert.equal(requests("streams/play")[0].body.start_secs, 0);
});

test("Brain's receipt orders a Stop against concurrent season reads and socket updates, even with a skewed TV clock", async () => {
  const at = "2026-12-01T12:01:00.123456Z";
  for (const replyFirst of [true, false]) for (const socket of [true, false]) {
    for (const [receipt_at, incoming, expected] of [
      [at, "2026-12-01T12:01:00.123455Z", 315],
      [at, "2026-12-01T12:01:00.123457Z", 45],
      [undefined, "2026-12-01T12:02:00Z", 45],
    ]) {
      const { start, brain, server, handleWsEvent } = shell(sam);
      const stop = Promise.withResolvers();
      let row = episodeReceipt(1, { duration_secs: 1200, position_secs: 1200 });
      await start();
      server.route = req => req.path === "progress" ? stop.promise :
        req.path === "series/42/season/1" && response(seasonRows(row));
      await brain.getSeasonRaw(42, 1);
      const post = brain.postProgress({ ...row, media_id: "anime:42", position_secs: 315, percent: 26,
        watched: false, playback_id: "rewatch", last_played: "2099-01-01T00:00:00Z" });
      row = { ...row, position_secs: 45, percent: 4, watched: false, last_played: incoming };
      const accept = async () => { stop.resolve(response({ applied: true, receipt_at })); await post; };
      if (replyFirst) await accept();
      if (socket) handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: row });
      else await brain.getSeasonRaw(42, 1);
      if (!replyFirst) await accept();
      const result = brain.getIndexedMedia("tv:42").episodes[1][1];
      assert.equal(result.position_secs, expected, JSON.stringify({ replyFirst, socket, receipt_at, incoming }));
      assert.equal(result.last_played, expected === 315 ? at : incoming);
    }
  }
});

test("a clear or Undo supersedes only the affected Stop in either reply order", async () => {
  for (const replyFirst of [true, false]) for (const [edit, expected] of [
    ["unmark", undefined], ["remove", undefined], ["undo", 54], ["other episode", 315],
  ]) {
    const { start, brain, server, handleWsEvent } = shell(sam);
    const stop = Promise.withResolvers();
    const restored = episodeReceipt(1, { duration_secs: 1200, position_secs: 54, percent: 4.5, watched: false });
    await start();
    server.route = req => req.path === "progress" ? stop.promise : req.path === "history/restore" &&
      response({ media_id: "tv:42", restored_rows: 1, latest_progress: restored });
    const post = brain.postProgress({ ...restored, media_id: "anime:42",
      playback_id: "rewatch", position_secs: 315, percent: 26.25 });
    const accept = async () => {
      stop.resolve(response({ applied: true, receipt_at: "2026-12-01T12:01:00Z" }));
      await post;
    };
    if (replyFirst) await accept();
    if (edit === "unmark" || edit === "other episode") {
      handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "tv:42",
        scope: "episode", season: 1, episode: edit === "unmark" ? 1 : 2, watched: false });
    } else handleWsEvent({ type: "history_removed", viewer_id: sam, media_id: "tv:42" });
    if (edit === "undo") await brain.restoreHistory("undo");
    if (!replyFirst) await accept();
    const row = brain.getIndexedMedia("series:42")?.episodes?.[1]?.[1];
    assert.equal(row?.position_secs, expected, edit);
  }
});

test("Undo succeeds when its original removal echo follows the HTTP response", async () => {
  for (const receiptFirst of [true, false]) {
    const { start, brain, server, handleWsEvent, executeCommand, actions } = shell(sam);
    const progress = episodeReceipt(2, { duration_secs: 1200, position_secs: 540, percent: 45, watched: false });
    const pending = Promise.withResolvers();
    server.route = req => req.path === "history/restore" ? pending.promise :
      req.path === "history/remove" && response({ removal_id: "undo", removed_rows: 1 });
    await start();
    await executeCommand({ cmd: "remove_history", media_id: "anime:42" });
    const undo = executeCommand({ cmd: "restore_history", removal_id: "undo" });
    const removed = { type: "history_removed", viewer_id: sam, media_id: "series:42" };
    const restored = { type: "watch_progress", viewer_id: sam, progress };
    handleWsEvent(removed);
    if (receiptFirst) handleWsEvent(restored);
    pending.resolve(response({ media_id: progress.media_id, restored_rows: 1, latest_progress: progress }));
    await undo;
    await flush();
    if (!receiptFirst) handleWsEvent(restored);
    const reply = actions().find(a => a.action === "restore");
    assert.equal(reply.ok, true);
    assert.equal(reply.latest_progress.position_secs, 540);
    assert.equal(brain.getIndexedMedia(progress.media_id).episodes[1][2].position_secs, 540);
    handleWsEvent(removed);
    assert.equal(brain.getIndexedMedia(progress.media_id).episodes?.[1]?.[2], undefined);
  }
});

test("Undo's delayed HTTP response cannot revive a newer history removal or watched edit", async () => {
  for (const action of ["history_removed", "watched_changed"]) {
    const { start, brain, server, handleWsEvent, executeCommand, requests, actions } = shell(sam);
    const progress = episodeReceipt(1, { duration_secs: 600, position_secs: 300, percent: 50, watched: false });
    const pending = Promise.withResolvers();
    server.route = req => req.path === "history/restore" ? pending.promise :
      req.path === "series/42/season/1" && response(seasonRows(null));
    await start();
    const remove = { type: "history_removed", viewer_id: sam, media_id: "series:42" };
    handleWsEvent(remove);
    const undo = executeCommand({ cmd: "restore_history", removal_id: "undo" });
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
    if (action === "history_removed") handleWsEvent(remove);
    else handleWsEvent({ type: action, viewer_id: sam, media_id: "anime:42", scope: "episode",
      watched: false, season: 1, episode: 1 });
    pending.resolve(response({ media_id: progress.media_id, restored_rows: 1, latest_progress: progress }));
    await undo;
    await flush();
    const reply = actions().find(a => a.action === "restore");
    assert.equal(reply.ok, false);
    assert.equal(reply.latest_progress, undefined);
    assert.equal(JSON.parse(await brain.getSeasonRaw(42, 1)).episodes[0].progress, null);
    executeCommand({ cmd: "play_media", media_id: progress.media_id, season: 1, episode: 1 });
    await flush();
    assert.equal(requests("streams/play")[0].body.start_secs, 0);
  }
});

test("wide cards center a poster on the matte until landscape art arrives", async () => {
  const { start, applySnapshots, state } = shell();
  await start();
  const item = { title: "Show", poster: "/poster.jpg" };
  const update = () => applySnapshots({ grid: { landscape: true, items: [item] } });
  update();
  const card = state.gridCards[0];
  assert.ok(card.querySelector(".card-portrait"));
  item.backdrop = "/backdrop.jpg";
  update();
  assert.equal(card.querySelector(".card-portrait"), null);
  assert.ok(card.querySelector(".card-img"));
});

test("standalone AniList special keeps its season-one unit across detail, pagination and playback", async () => {
  const { start, server, executeCommand, requests, feeds } = shell(sam);
  const units = [{ unit: 1, unit_kind: "special", progress: episodeReceipt(1, {
    media_id: "al:123", season: 1, episode: 1, duration_secs: 1200, position_secs: 120, percent: 10, watched: false,
  }) }];
  server.route = req => req.path === "works/41" ? response({
    work_id: 41, item: { id: "al:123", title: "Special" }, spine: [{ work_id: 41, media_id: "al:123", entity_kind: "special" }],
    units, next_up: { unit: 1, unit_kind: "special" },
  }) : req.path === "works/41/units" && response({ units, total: 1 });
  await start();
  executeCommand({ cmd: "load_work", media_id: "al:123", work_id: 41 });
  await flush();
  const detail = () => feeds.filter(f => f.kind === ABI.FeedKind.series).at(-1).data;
  assert.equal(detail().episodes[0].season, 1);
  assert.equal(detail().next_up.season, 1);
  executeCommand({ cmd: "load_work_season", media_id: "al:123", season: 1, work_id: 41 });
  await flush();
  assert.equal(detail().episodes[0].season, 1);
  executeCommand({ cmd: "play_media", media_id: "al:123", season: 1, episode: 1, season_is_spine: true });
  await flush();
  const play = requests("streams/play")[0].body;
  assert.deepEqual([play.season, play.episode, play.start_secs], [1, 1, 120]);
});

test("a special watched event updates only its own cour, including Up Next", async () => {
  const { start, state, handleWsEvent } = shell(sam);
  await start();
  const q = state.playbackQueueCtx = {
    series_id: "al:123", loaded_season: 1, container_season: 2,
    seasons: [{ season_number: 1, work_id: 41, media_id: "al:123" }, { season_number: 2, work_id: 59, media_id: "al:456" }],
    episodes: [{ season: 1, episode: 1 }, { season: 0, episode: 1 }],
    next_episode: { season: 0, episode: 1, display_season: 2, watched: false },
  };
  const mark = (work_id, media_id) => handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id,
    work_id, kind: "anime", scope: "episode", season: 0, episode: 1, watched: true });
  mark(41, "al:123");
  assert.equal(q.episodes[0].progress, undefined);
  assert.equal(q.episodes[1].progress.watched, true);
  assert.equal(q.next_episode.watched, false);
  mark(59, "al:456");
  assert.equal(q.next_episode.watched, true);
});

test("an inline special plays with its own season-zero bookmark on the selected work", async () => {
  const { start, server, brain, executeCommand, requests } = shell(sam);
  const spine = [{ work_id: 41, media_id: "al:123" }, { work_id: 59, media_id: "al:456" }];
  const unit = (season, position_secs) => ({ unit: 1, unit_kind: season ? "episode" : "special",
    progress: episodeReceipt(1, { media_id: "al:123", kind: "anime", season, duration_secs: 1200,
      position_secs, percent: position_secs / 12, watched: false }) });
  server.route = req => req.path === "works/59" && response({
    work_id: 59, item: { id: "al:456", title: "Show" }, active_work_id: 41,
    spine, total_units: 2, units: [unit(1, 540), unit(0, 120)],
  });
  await start();
  executeCommand({ cmd: "load_work", media_id: "al:456", work_id: 59 });
  await flush();
  const rows = brain.getIndexedMedia("al:123").episodes;
  assert.equal(rows[1][1].position_secs, 540);
  assert.equal(rows[0][1].position_secs, 120);
  executeCommand({ cmd: "play_media", media_id: "al:456", season: 0, episode: 1, display_season: 1, season_is_spine: true });
  await flush();
  for (const path of ["streams/resolve", "streams/play"]) {
    const { media_id, season, episode } = requests(path)[0].body;
    assert.deepEqual([media_id, season, episode], ["al:123", 0, 1]);
  }
  assert.equal(requests("streams/play")[0].body.start_secs, 120);
  await executeCommand({ cmd: "mark_watched", media_id: "al:456", title: "Show", kind: "anime", work_id: 59,
    scope: "episode", watched: true, season: 0, episode: 1, display_season: 1 });
  const mark = requests("watched")[0].body;
  assert.deepEqual([mark.media_id, mark.work_id, mark.season, mark.episode], ["al:123", 41, 0, 1]);
});

test("editing the second native work cannot erase another part occupying display season one", async () => {
  for (const edited of ["al:456", "work:59"]) for (const watched of [true, false]) {
    const { start, server, requests, handleWsEvent, executeCommand } = shell(sam);
    const spine = [{ work_id: 41, media_id: "al:123" }, { work_id: 59, media_id: "al:456" }];
    const progress = episodeReceipt(1, { media_id: "al:123", kind: "anime", duration_secs: 1200,
      position_secs: 540, percent: 45, watched: false });
    const root = { work_id: 59, item: { id: "al:456", title: "Show", kind: "anime" },
      active_work_id: 41, spine, total_units: 1, units: [{ unit: 1, progress }] };
    server.route = req => req.path === "works/59" ? response(root) :
      req.path === "works/41/units" && response({ total: 1, units: root.units });
    await start();
    executeCommand({ cmd: "load_work", media_id: "al:456", work_id: 59 });
    await flush();
    if (edited === "work:59") {
      executeCommand({ cmd: "load_work_season", media_id: "al:456", season: 1, work_id: 41 });
      await flush();
    }
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: episodeReceipt(1,
      { media_id: edited, watched, position_secs: watched ? 1 : 0, percent: watched ? 100 : 0 }) });
    handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: edited, kind: "anime", work_id: 59,
      scope: "season", season: 1, episode: 1, watched, updated: 1 });
    executeCommand({ cmd: "play_media", media_id: "al:456", season: 1, episode: 1, season_is_spine: true });
    await flush();
    const play = requests("streams/play")[0].body;
    assert.deepEqual([play.media_id, play.season, play.start_secs], ["al:123", 1, 540]);
  }
});

test("native episode, season and film watched commands use the selected part on the wire and display coordinates in replies", async () => {
  const { start, server, executeCommand, requests, actions } = shell(sam);
  const spine = [{ work_id: 41, media_id: "al:123", title: "First" }, { work_id: 59, media_id: "al:456", title: "Second" },
    { work_id: 81, media_id: "al:789", title: "The Film", entity_kind: "movie" }];
  server.route = req => req.path === "works/59" &&
    response({ work_id: 59, item: { id: "al:456", title: "Show" }, active_work_id: 59, spine, units: [] });
  await start();
  executeCommand({ cmd: "load_work", media_id: "al:456", work_id: 59 });
  await flush();
  const mark = { cmd: "mark_watched", media_id: "al:456", title: "Show", kind: "anime", work_id: 59, watched: true };
  await executeCommand({ ...mark, scope: "episode", season: 1, episode: 2 });
  await executeCommand({ ...mark, scope: "season", season: 2 });
  await executeCommand({ ...mark, scope: "episode", season: 3, episode: 1 });
  await flush();
  assert.deepEqual(requests("watched").map(r => r.body), [
    { media_id: "al:123", work_id: 41, kind: "anime", title: "First", scope: "episode", season: 1, episode: 2, watched: true },
    { media_id: "al:456", work_id: 59, kind: "anime", title: "Second", scope: "season", season: 1, watched: true },
    { media_id: "al:789", work_id: 81, kind: "movie", title: "The Film", scope: "title", watched: true },
  ]);
  assert.deepEqual(actions().filter(a => a.action === "mark_watched").map(a => [a.media_id, a.season, a.episode]),
    [["al:456", 1, 2], ["al:456", 2, undefined], ["al:456", 3, 1]]);
});

test("native manual picks, remote resumes and film playback use the actual part's bookmark", async () => {
  const { start, server, brain, state, executeCommand, handleWsEvent, requests } = shell(sam);
  const spine = [{ work_id: 41, media_id: "al:123" }, { work_id: 59, media_id: "al:456" },
    { work_id: 81, media_id: "al:789", entity_kind: "movie" }];
  const row = (media_id, position_secs, film) => ({ unit: 1, progress: episodeReceipt(1, {
    media_id, kind: film ? "movie" : "anime", duration_secs: 1200, position_secs, percent: position_secs / 12,
    watched: false, season: film ? null : 1, episode: film ? null : 1 }) });
  const source = { id: "source", cached: true, score: 10 };
  server.route = req => {
    if (req.path === "works/59") return response({ work_id: 59, item: { id: "al:456", title: "Show" },
      active_work_id: 59, spine, units: [row("al:456", 690)] });
    if (req.path === "works/41/units") return response({ total: 1, units: [row("al:123", 540)] });
    if (req.path === "works/81/units") return response({ total: 1, units: [row("al:789", 720, true)] });
    if (req.path === "streams/resolve") return response({ candidates: [source], auto_play: source });
  };
  await start();
  executeCommand({ cmd: "load_work", media_id: "al:456", work_id: 59 });
  await flush();
  executeCommand({ cmd: "load_work_season", media_id: "al:456", season: 1, work_id: 41 });
  await flush();
  assert.equal(brain.getIndexedMedia("work:41").episodes[1][1].position_secs, 540);
  assert.equal(brain.getIndexedMedia("al:456").episodes[1][1].position_secs, 690);
  executeCommand({ cmd: "fetch_streams", media_id: "al:456", season: 1, episode: 1, season_is_spine: true, request_id: 3 });
  await flush();
  executeCommand({ cmd: "play_stream", resolve_id: state.resolvedSources.resolveId, stream_id: source.id });
  await flush();
  handleWsEvent({ type: "play_media", viewer_id: sam, media_id: "al:456", season: 1, episode: 1 });
  await flush();
  executeCommand({ cmd: "load_work_season", media_id: "al:456", season: 3, work_id: 81 });
  await flush();
  executeCommand({ cmd: "play_media", media_id: "al:456", season: 3, episode: 1, season_is_spine: true });
  await flush();
  assert.deepEqual(requests("streams/play").map(({ body }) => [body.media_id, body.season, body.episode, body.start_secs]),
    [["al:123", 1, 1, 540], ["al:456", 1, 1, 690], ["al:789", undefined, undefined, 720]]);
  assert.equal(requests("streams/resolve").at(-1).body.kind, "movie");
});

test("a pending backup stream cannot take playback back after Catch or a policy change", async () => {
  for (const catchOnPhone of [true, false]) {
    const { start, server, requests, player, executeCommand, handleWsEvent, tryNextFallback } = shell(sam);
    const backup = Promise.withResolvers();
    const primary = { id: "first", score: 9, cached: true };
    const other = { id: "other", score: 7, cached: true };
    const media_id = "movie:7";
    server.route = req => req.path === "streams/resolve" ?
      response({ candidates: [primary, other], auto_play: primary, auto_fallback_indices: [1] }) :
      req.path === "streams/play" && (req.body.stream_id === "first" ?
        response({ url: "https://video.test/first", playback_id: "first" }) : backup.promise);
    await start();
    executeCommand({ cmd: "play_media", media_id });
    await flush();
    assert.equal(tryNextFallback(95), true);
    await flush();
    handleWsEvent(catchOnPhone ? { type: "playhead_moved", viewer_id: sam, media_id,
      playback_id: "phone", prev_playback_id: "first", epoch: 2 } : { type: "profiles_changed" });
    backup.resolve(response({ url: "https://video.test/other", playback_id: "second", lease_id: "other" }));
    await flush();
    assert.equal(player.playbackId, "first");
    assert.equal(player.yielded, catchOnPhone);
    assert.deepEqual(requests("streams/release").map(req => req.body.lease_id), ["other"]);
  }
});

test("only accepted positions enter the LG resume cache and Undo fences old superseded receipts", async () => {
  const { start, server, brain, requests, player, handleWsEvent, executeCommand } = shell(sam);
  const media_id = "movie:42";
  await start();
  await player.start({ mediaId: media_id, playbackId: "ours", url: "https://video.test/tv" });
  const pending = Promise.withResolvers();
  let reply = response({ applied: true });
  server.route = req => req.path === "progress" && reply;
  player._reportProgress(false, false);
  await flush();
  const cached = () => brain.getIndexedMedia(media_id).progress.position_secs;
  assert.equal(cached(), 95);
  player.video.currentTime = 87;
  reply = response({ applied: false, reason: "stale" });
  player._reportProgress(false, false);
  await flush();
  assert.equal(player.yielded, false);
  assert.equal(cached(), 95);
  reply = pending.promise;
  player._reportProgress(false, false);
  await flush();
  const moved = { type: "playhead_moved", viewer_id: sam, media_id, prev_playback_id: "ours",
    playback_id: "phone", owner_device: "phone", epoch: 2, position_secs: 111 };
  handleWsEvent(moved);
  handleWsEvent({ ...moved, epoch: 3, playback_id: "ours", owner_device: device });
  handleWsEvent(moved);
  pending.resolve(response({ applied: false, reason: "superseded" }));
  await flush();
  assert.equal(player.yielded, false);
  executeCommand({ cmd: "playback_play" });
  assert.equal(requests("streams/resolve").length, 0);
  assert.equal(cached(), 111);

  // If the socket missed a later Catch, the HTTP receipt itself is sufficient.
  reply = response({ applied: false, reason: "superseded" });
  player._reportProgress(false, false);
  await flush();
  assert.equal(player.yielded, true);
  assert.equal(cached(), 111);
});

test("a delayed accepted LG stop cannot displace newer Home or socket progress", async () => {
  for (const socket of [true, false]) {
    const { start, server, brain, handleWsEvent, player } = shell(sam);
    const unit = { media_id: "series:42", season: 1, episode: 2 };
    const progress = { ...unit, position_secs: 150, percent: 75 };
    const stop = Promise.withResolvers();
    await start();
    await player.start({ mediaId: unit.media_id, season: 1, episode: 2, url: "https://video.test/tv" });
    server.route = req => req.path === "home" && !socket ?
      response({ rails: [{ id: "continue_watching_tv", items: [{ id: unit.media_id, progress }] }] }) :
      req.path === "progress" && stop.promise;
    brain.indexEpisode(unit.media_id, 1, 2, { position_secs: 90 });
    player.stop();
    assert.equal(brain.getIndexedMedia(unit.media_id).episodes[1][2].position_secs, 90);
    if (socket) handleWsEvent({ type: "watch_progress", viewer_id: sam, progress });
    else await brain.getHomeRaw();
    await flush();
    stop.resolve(response({ applied: true }));
    await flush();
    assert.equal(brain.getIndexedMedia(unit.media_id).episodes[1][2].position_secs, 150);
  }
});

test("Owned only follows hybrid discovery and refreshes an open work season without losing the preference", async () => {
  const { start, server, requests, state, frame, executeCommand, storage } = shell(sam);
  let library = { enabled: false };
  server.route = req => req.path === "discovery" ? response({ categories: [], library }) :
    req.path === "works/41/units" && response({ units: [], total: 0 });
  await start();
  frame.screen_mode = ABI.ScreenMode.series_detail;
  const setFilter = owned_only => executeCommand({ cmd: "set_playback_settings", owned_only });
  setFilter(true);
  assert.equal(state.brain.ownedOnly, false);
  executeCommand({ cmd: "load_work_season", media_id: "al:123", season: 2, work_id: 41 });
  await flush();
  for (const only of [false, true, false]) {
    library = { enabled: true, library_only: only };
    executeCommand({ cmd: "load_discovery" });
    await flush();
    assert.equal(state.brain.ownedOnly, !only);
    assert.equal(JSON.parse(storage.get("velvet_tv_prefs_v1")).owned_only, true);
  }
  setFilter(false);
  await flush();
  assert.deepEqual(requests("works/41/units").map(req => req.search.includes("owned_only=1")), [false, true, false, true, false]);
});

test("playback and caption edits follow the viewer, coalesce repeats and retain newer socket fields", async () => {
  const { start, server, requests, state, feeds, player, storage, handleWsEvent, executeCommand } = shell(sam);
  const pending = Promise.withResolvers();
  const writes = () => requests("playback/prefs").filter(req => req.method === "POST");
  let prefs = { rev: 5, subtitle_lang: "ja", audio_lang: "es" };
  server.route = req => {
    if (req.path === "discovery") return response({ categories: [], library: { enabled: true, library_only: false } });
    if (req.path !== "playback/prefs") return null;
    if (req.method === "POST") {
      if (writes().length === 1) return pending.promise;
      prefs = { ...prefs, ...req.body, rev: prefs.rev + 1 };
    }
    return response(prefs);
  };
  await start();
  assert.equal(state.playbackPrefs.audio_lang, "es");
  executeCommand({ cmd: "set_playback_settings", audio_output: "optical_spdif", audio_lang: "ja", owned_only: true,
    auto_play_next: false, volume_leveling: true, seek_step_secs: 30, skip_segments: "auto_all", chapters_enabled: true });
  assert.deepEqual(writes()[0].body, { audio_lang: "ja", volume_leveling: true, seek_step_secs: 30,
    auto_play_next: false, skip_segments: "auto_all", chapters: true });
  executeCommand({ cmd: "set_subtitle_settings", lang: "en", style: "cinema", translate_foreign: false,
    default_mode: "off", opacity: "solid", color: "gold", size: "large", position: "raised",
    stream_styling: "as_authored", speaker_sfx: false });
  executeCommand({ cmd: "set_subtitle_settings", lang: "fr" });
  assert.equal(writes().length, 1);
  const earlier = { ...prefs, ...writes()[0].body, rev: 6 };
  prefs = { ...earlier, rev: 7, subtitle_lang: "es", seek_step_secs: 10 };
  handleWsEvent({ type: "playback_prefs", viewer_id: sam, ...prefs });
  assert.equal(player.preferredSubLang, "fr");
  pending.resolve(response(earlier));
  await flush();
  assert.equal(writes().length, 2);
  assert.deepEqual(writes()[1].body, { subtitle_default: "off", subtitle_lang: "fr",
    subtitle_translate_foreign: false, subtitle_style: "cinema", subtitle_opacity: "solid",
    subtitle_color: "gold", subtitle_size: "large", subtitle_position: "raised",
    subtitle_stream_styling: "as_authored", subtitle_speaker_sfx: false });
  assert.ok(writes().every(req => req.headers["X-Velvet-Profile"] === sam));
  const last = feeds.filter(f => f.kind === ABI.FeedKind.settings).at(-1).data;
  assert.equal(last.translate_foreign, false);
  assert.equal(last.chapters_enabled, true);
  assert.equal(last.seek_step_secs, 10);
  assert.equal(last.sub_lang, "fr");
  assert.equal(last.sub_style, "cinema");
  const hardware = JSON.parse(storage.get("velvet_tv_prefs_v1"));
  assert.equal(hardware.audio_output, "optical_spdif");
  assert.equal(hardware.owned_only, true);
  assert.equal(state.brain.ownedOnly, true);
  assert.ok(!Object.keys(last).some(k => k in hardware));
  handleWsEvent({ type: "playback_prefs", viewer_id: sam, rev: 9, subtitle_translate_foreign: true });
  assert.equal(feeds.at(-1).data.translate_foreign, true);
  executeCommand({ cmd: "reset_settings" });
  await flush();
  assert.equal(state.brain.ownedOnly, false);
  assert.equal(Object.keys(writes().at(-1).body).length, 17);
  assert.equal(writes().at(-1).body.blur_unwatched_episodes, false);
  assert.equal(state.playbackPrefs.audio_lang, "original");
  assert.equal(player.preferredSubLang, "device_default");
});

test("Library sort is stored in this TV's prefs, kept across viewers, and cleared by reset_settings (#156)", async () => {
  const { start, storage, executeCommand } = shell(sam);
  await start();
  const stored = () => JSON.parse(storage.get("velvet_tv_prefs_v1") || "{}");
  await executeCommand({ cmd: "set_playback_settings", poster_size: "compact" });
  await executeCommand({ cmd: "set_library_sort", sort: "az" });
  assert.equal(stored().library_sort, "az");
  assert.equal(stored().poster_size, "compact", "storing the sort keeps the other TV prefs");
  await executeCommand({ cmd: "set_library_sort", sort: "sideways" });
  assert.equal(stored().library_sort, "recent", "an unknown sort falls back to the default, never junk");
  await executeCommand({ cmd: "set_library_sort", sort: "az" });

  // Switching viewers keeps this TV's sort, like Poster size.
  await executeCommand(select("household", sam));
  assert.equal(stored().library_sort, "az");

  await executeCommand({ cmd: "reset_settings" });
  assert.equal(stored().library_sort, undefined);
  assert.equal(stored().poster_size, undefined);
});

test("failed preference writes roll back, late replies and temporary viewers cannot write into the next profile", async () => {
  const { start, server, requests, state, player, executeCommand } = shell(sam);
  await start();
  const pending = Promise.withResolvers();
  let fail = true;
  server.route = req => req.path === "playback/prefs" && req.method === "POST" &&
    (fail ? response({}, 500) : pending.promise);
  executeCommand({ cmd: "set_subtitle_settings", lang: "fr" });
  await flush();
  assert.equal(player.preferredSubLang, "ja");
  fail = false;
  executeCommand({ cmd: "set_subtitle_settings", lang: "fr" });
  executeCommand({ cmd: "set_subtitle_settings", lang: "es" });
  await executeCommand(select("viewer:alex", sam));
  executeCommand({ cmd: "set_subtitle_settings", lang: "es" });
  await executeCommand(select("household", "viewer:alex"));
  pending.resolve(response({ subtitle_lang: "fr", rev: 10 }));
  await flush();
  assert.equal(state.playbackPrefs.sub_lang, "en");
  assert.equal(player.preferredSubLang, "en");
  assert.deepEqual(requests("playback/prefs").map(r => [r.method, r.headers["X-Velvet-Profile"]]),
    [["GET", sam], ["POST", sam], ["POST", sam], ["GET", "household"]]);
});

test("Guest keeps the lease alive without storing Home, fit, preferences, outcomes, progress, Saved or Radar", async () => {
  const { start, player, storage, calls, brain, requests, intervals, executeCommand } = shell();
  await start();
  const stored = [...storage];
  await executeCommand(select("guest"));
  assert.equal(brain.getCachedHome(), null);
  assert.equal(requests("home").at(-1).headers["X-Velvet-Profile"], "guest");
  assert.deepEqual(requests("radar").map(req => req.headers["X-Velvet-Profile"]), ["household"]);
  const after = calls.length;
  await player.start({ url: "https://video.test/guest", mediaId: "series:42", season: 1, episode: 1, leaseId: "guest-lease" });
  player.setVideoFit("fill", true);
  player._sendOutcome("ok");
  intervals.at(-1)();
  player.video.paused = true;
  player.video.currentTime = 1;
  intervals.at(-1)();
  player.stop(false);
  await brain.postProgress({ media_id: "movie:2", position_secs: 12 });
  await executeCommand({ cmd: "set_saved", media_id: "series:42", saved: true });
  await executeCommand({ cmd: "set_radar", media_id: "series:42", mode: "copy" });
  await executeCommand({ cmd: "set_nav_sound", sound: "amber_chime" });
  await executeCommand({ cmd: "set_playback_settings", audio_output: "external" });
  await executeCommand({ cmd: "set_subtitle_settings", lang: "es", translate_foreign: false });
  await executeCommand({ cmd: "set_lights_out", mins: 80 });
  await executeCommand({ cmd: "set_wrestling_enabled", enabled: true });
  await executeCommand({ cmd: "reset_settings" });
  assert.deepEqual(calls.slice(after).map(req => req.path), ["progress", "progress", "progress", "streams/release"]);
  assert.deepEqual(requests("progress").map(req => req.body.playback_stopped), [false, false, true]);
  assert.ok(requests("progress").every(req => req.headers["X-Velvet-Profile"] === "guest" &&
    req.body.viewer_id === "guest" && req.body.lease_id === "guest-lease"));
  assert.equal(brain.getIndexedMedia("series:42"), null);
  assert.deepEqual([...storage], stored);
});

test("entering movie, series or anime details refreshes Radar once per title, not per season", async () => {
  const { start, requests, executeCommand } = shell(sam);
  await start();
  const open = async cmd => {
    executeCommand(cmd);
    await flush();
  };
  const before = requests("radar").length;
  await open({ cmd: "load_connections", media_id: "movie:7" });
  await open({ cmd: "load_series", tmdb_id: 7 });
  await open({ cmd: "load_season", tmdb_id: 7, season: 2 });
  await open({ cmd: "load_work", work_id: 7 });
  const refreshes = requests("radar").slice(before);
  assert.equal(refreshes.length, 3);
  assert.ok(refreshes.every(r => r.method === "GET" && r.headers["X-Velvet-Profile"] === sam));
  await executeCommand(select("guest", sam));
  const guest = requests("radar").length;
  await open({ cmd: "load_connections", media_id: "movie:8" });
  assert.equal(requests("radar").length, guest);
});

test("a scoped Radar event quietly refreshes status and waits for the browse wall to update Home", async () => {
  const { start, handleWsEvent, requests, state, player, applyFrameBlock, actions, frame, el } = shell(sam);
  await start();
  frame.focus_zone = ABI.FocusZone.content_grid;
  const change = { type: "radar_changed", viewer_id: sam };
  for (const viewer_id of [undefined, "household", "guest"]) handleWsEvent({ ...change, viewer_id });
  assert.equal(requests("radar").length, 1);
  assert.equal(requests("home").length, 1);
  handleWsEvent(change);
  await flush();
  assert.equal(requests("radar").length, 2);
  assert.equal(requests("home").length, 2);
  assert.deepEqual(actions().at(-1).items, [radar]);
  await player.start({ mediaId: "movie:2", url: "https://video.test/movie" });
  handleWsEvent(change);
  await flush();
  assert.equal(requests("radar").length, 3);
  assert.equal(requests("home").length, 2);
  assert.equal(player.active, true);
  assert.equal(state.radarHomeStale, true);
  player.stop(true);
  frame.section = ABI.Section.search;
  applyFrameBlock(true);
  assert.equal(requests("home").length, 2);
  frame.section = ABI.Section.movies;
  applyFrameBlock(true);
  applyFrameBlock(true);
  await flush();
  assert.equal(requests("home").length, 3);
  assert.equal(requests("radar").length, 3);
  assert.equal(state.radarHomeStale, false);
  assert.equal(el("toast").hidden, true);
});

test("booting from an old offline Home keeps ordinary rails and strips every Newly Ready section", async () => {
  const { start, storage, state, feeds, brain, server } = shell(sam);
  const keep = { id: "continue_watching_tv", items: [{ id: "series:23", title: "Keep" }] };
  const arrivals = ["newly_ready", "newly_ready_tv", "newly_ready_movies", "newly_ready_anime"]
    .map(id => ({ id, items: [{ id: "movie:42", title: "Expired" }] }));
  const raw = JSON.stringify({ rails: [...arrivals, keep] });
  storage.set("velvet_home_cache_v2", JSON.stringify({ brainId: "brain-one", viewerId: sam, raw, ts: 1 }));
  server.route = req => req.path === "home" ? response({}, 503) : req.path === "radar" && response({ items: [] });
  await start();
  assert.deepEqual(feeds.filter(f => f.kind === ABI.FeedKind.home).map(f => f.data), [{ rails: [keep] }]);
  assert.deepEqual(JSON.parse(state.lastHomeRaw), { rails: [keep] });
  assert.equal(brain.getIndexedMedia("series:23").title, "Keep");
  assert.equal(brain.getIndexedMedia("movie:42"), null);
});

test("an older Home response cannot undo a newly ready rail or repopulate the offline cache", async () => {
  const { start, state, brain, server, requests, handleWsEvent, frame, storage } = shell(sam);
  await start();
  frame.focus_zone = ABI.FocusZone.content_grid;
  const old = Promise.withResolvers();
  const fresh = { rails: [{ id: "newly_ready_movies", items: [{ id: "movie:42", title: "Fresh" }] }] };
  server.route = req => req.path === "home" && (requests("home").length === 2 ? old.promise : response(fresh));
  handleWsEvent({ type: "home_updated", viewer_id: sam });
  handleWsEvent({ type: "radar_changed", viewer_id: sam });
  await flush();
  old.resolve(response({ rails: [{ id: "other", items: [{ id: "movie:42", title: "Stale" }] }] }));
  await flush();
  assert.deepEqual(JSON.parse(state.lastHomeRaw), fresh);
  assert.deepEqual(JSON.parse(brain.getCachedHome()), { rails: [] });
  assert.deepEqual(JSON.parse(JSON.parse(storage.get("velvet_home_cache_v2")).raw), { rails: [] });
  assert.equal(brain.getIndexedMedia("movie:42").title, "Fresh");
});

test("Saved changes and successful Radar writes invalidate cached and pending personal metadata", async () => {
  for (const remote of [true, false]) {
    const { start, server, requests, brain, handleWsEvent, executeCommand, feeds } = shell(sam);
    await start();
    const old = Promise.withResolvers();
    const stale = { id: "series:7", title: "Older", saved: !remote };
    const fresh = { id: "series:7", title: "Latest", saved: remote };
    let changed = false;
    server.route = req => {
      if (req.path === "feed/popular") return response({ items: [changed ? fresh : stale] });
      if (["feed/trending", "feed/saved_tv", "series/7"].includes(req.path)) {
        if (!changed) return old.promise;
        return response({ item: fresh, items: [fresh] });
      }
    };
    await brain.getFeedRaw("popular");
    await brain.getFeedRaw("popular");
    assert.equal(requests("feed/popular").length, 1);
    executeCommand({ cmd: "load_feed", feed: "trending" });
    executeCommand({ cmd: "load_feed", feed: "saved_tv" });
    executeCommand({ cmd: "load_series", tmdb_id: 7 });
    await flush();
    const cached = brain.getFeedRaw("popular");
    changed = true;
    if (remote) handleWsEvent({ type: "saved_changed", media_id: fresh.id, saved: true, viewer_id: sam });
    else await executeCommand({ cmd: "set_radar", media_id: fresh.id, mode: "copy" });
    old.resolve(response({ item: stale, items: [stale] }));
    await flush();
    assert.equal(brain.getCachedHome(), null);
    assert.equal(brain.getIndexedMedia(fresh.id).title, fresh.title);
    if (remote) assert.deepEqual(JSON.parse(await cached).items, [fresh]);
    assert.deepEqual(JSON.parse(await brain.getFeedRaw("popular")).items, [fresh]);
    assert.deepEqual(JSON.parse(await brain.getFeedRaw("trending")).items, [fresh]);
    assert.equal(requests("feed/trending").length, 2);
    const displayed = feeds.filter(f => f.kind === ABI.FeedKind.feed || f.kind === ABI.FeedKind.series);
    assert.equal(displayed.length, 2); // Saved replaced Trending before it answered
    assert.ok(displayed.every(f => f.data.item.saved === fresh.saved));
  }
});

test("a Saved change while fetching a long work's episodes revalidates its title before rendering", async () => {
  const { start, server, feeds, executeCommand, handleWsEvent, requests } = shell(sam);
  const units = Promise.withResolvers();
  await start();
  server.route = req => {
    if (req.path === "works/6") return response({ work_id: 6, title: "Long work",
      total_units: 2, units: [], saved: requests(req.path).length > 1 });
    if (req.path === "works/6/units") return units.promise;
  };
  executeCommand({ cmd: "load_work", media_id: "work:6", work_id: 6 });
  await flush();
  assert.equal(requests("works/6/units").length, 1);
  handleWsEvent({ type: "saved_changed", media_id: "work:6", viewer_id: sam, saved: true });
  units.resolve(response({ total: 2, units: [{ unit: 1 }, { unit: 2 }] }));
  await flush();
  assert.deepEqual(feeds.filter(f => f.kind === ABI.FeedKind.series).map(f => f.data.item.saved), [true]);
});

test("Radar serializes successive choices after Back and dismisses only the displayed revision", async () => {
  const { start, server, requests, actions, executeCommand } = shell(sam);
  const ready = { ...radar, revision: "18446744073709551614" };
  const pending = Promise.withResolvers();
  const sends = () => requests("radar").filter(r => r.method === "POST");
  server.route = req => {
    if (req.path !== "radar") return null;
    if (req.method === "POST" && sends().length === 1) return pending.promise;
    return response({ items: sends().length ? [] : [ready] });
  };
  await start();
  assert.deepEqual(actions().at(-1).items, [ready]);
  const first = executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "dismiss", revision: ready.revision });
  const second = executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "season", season: 2 });
  const third = executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "stop" });
  assert.equal(sends().length, 1);
  assert.equal(sends()[0].body.revision, ready.revision);
  pending.resolve(response({ items: [] }));
  await Promise.all([first, second, third]);
  await flush();
  assert.deepEqual(requests("radar").map(r => r.body?.mode || "get"), ["get", "dismiss", "season", "stop", "get"]);
  assert.equal(sends()[1].body.revision, undefined);
  assert.deepEqual(actions().slice(-4).map(a => a.mode), ["dismiss", "season", "stop", undefined]);
  assert.deepEqual(actions().at(-1), { action: "radar", items: [], ok: true });
});

test("a queued Radar choice for a different season does not suppress the first reply", async () => {
  const { start, server, executeCommand, actions } = shell(sam);
  const pending = Promise.withResolvers();
  server.route = req => req.path === "radar" && req.body?.season === 1 && pending.promise;
  await start();
  const choose = season => executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "season", season });
  const first = choose(1);
  const second = choose(2);
  pending.resolve(response({}, 503));
  await Promise.all([first, second]);
  assert.deepEqual(actions().filter(a => a.mode === "season").map(a => [a.season, a.ok]), [[1, false], [2, true]]);
});

test("queued Radar writes never migrate to a different profile", async () => {
  const { start, server, requests, executeCommand, actions } = shell();
  await start();
  const pending = Promise.withResolvers();
  server.route = req => req.path === "radar" && req.method === "POST" && pending.promise;
  const first = executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "copy" });
  const second = executeCommand({ cmd: "set_radar", media_id: radar.media_id, mode: "stop" });
  await executeCommand(select(sam));
  const count = actions().length;
  pending.resolve(response({ items: [] }));
  await Promise.all([first, second]);
  assert.equal(requests("radar").filter(r => r.method === "POST").length, 1);
  assert.equal(actions().length, count);
});

test("Radar preserves requested mutation identity and ignores older refreshes", async () => {
  const { start, server, requests, actions, executeCommand } = shell();
  await start();
  const old = Promise.withResolvers();
  const cmd = { cmd: "set_radar", media_id: radar.media_id, title: "S", kind: "series", work_id: 7, season: 0, mode: "season" };
  server.route = req => req.path === "radar" && req.method === "GET" && old.promise;
  executeCommand({ cmd: "load_feed", feed: "saved_tv", page: 1 });
  for (const mode of ["season", "copy", "stop", "dismiss"]) {
    await executeCommand({ ...cmd, mode });
    const posted = requests("radar").at(-1);
    const { cmd: _, ...expected } = cmd;
    assert.equal(posted.method, "POST");
    assert.deepEqual(posted.body, { ...expected, mode });
    assert.deepEqual(actions().at(-1), { action: "radar", ok: true, items: [radar], media_id: radar.media_id, mode, season: 0 });
  }
  old.resolve(response({ items: [] }));
  await flush();
  assert.equal(actions().at(-1).mode, "dismiss");
  server.route = req => req.path === "radar" && response({ error: "unavailable" }, 503);
  await executeCommand(cmd);
  assert.deepEqual(actions().at(-1), { action: "radar", ok: false, media_id: radar.media_id, mode: cmd.mode, season: 0 });
  server.route = () => null;
  await executeCommand({ cmd: "set_saved", media_id: "movie:1", saved: true });
  await flush();
  assert.equal(actions().at(-2).action, "set_saved");
  assert.deepEqual(actions().at(-1), { action: "radar", ok: true, items: [radar] });
});

test("refreshes during a Radar mutation coalesce after its acknowledgement", async () => {
  const { start, server, actions, requests, executeCommand, handleWsEvent } = shell();
  await start();
  const post = Promise.withResolvers();
  server.route = req => req.path === "radar" && req.method === "POST" && post.promise;
  const writing = executeCommand({ cmd: "set_radar", media_id: "movie:77", mode: "stop" });
  handleWsEvent({ type: "home_updated" });
  handleWsEvent({ type: "saved_changed", media_id: "movie:77", saved: false });
  assert.equal(requests("radar").length, 2);
  post.resolve(response({ items: [] }));
  await writing;
  await flush();
  assert.equal(requests("radar").length, 3);
  assert.deepEqual(actions().slice(-2), [
    { action: "radar", ok: true, items: [], media_id: "movie:77", mode: "stop" },
    { action: "radar", ok: true, items: [radar] },
  ]);
});

test("late reads, writes and failures cannot repopulate a viewer after A → B → A", async () => {
  const { start, server, brain, state, feeds, executeCommand, requests } = shell();
  await start();
  const late = Promise.withResolvers(), failed = Promise.withResolvers();
  const paths = new Set(["home", "radar", "feed/trending", "series/7", "search", "recall",
    "media/series%3A7/connections", "connections/person/1", "saved", "history/remove", "works/9"]);
  server.route = req => paths.has(req.path) ? late.promise : req.path === "feed/saved_tv" && failed.promise;
  for (const cmd of [
    { cmd: "load_home" }, { cmd: "load_feed", feed: "trending" }, { cmd: "load_feed", feed: "saved_tv" },
    { cmd: "load_series", tmdb_id: 7 }, { cmd: "search", query: "old" },
    { cmd: "load_connections", media_id: "series:7" }, { cmd: "open_connection", kind: "person", id: "1" },
    { cmd: "set_saved", media_id: "series:7", saved: true }, { cmd: "remove_history", media_id: "series:7" },
    { cmd: "load_work", work_id: 9 },
  ]) executeCommand(cmd);
  await flush();
  for (const path of paths) assert.ok(requests(path).length, path);
  server.route = () => null;
  await executeCommand(select(sam));
  await executeCommand(select("household", sam));
  await flush();
  const count = feeds.length;
  const progress = { position_secs: 99 };
  brain.indexEpisode("series:7", 1, 2, progress);
  late.resolve(response({ items: [{ id: "movie:old", title: "Old" }], work_id: 9, total_units: 100 }));
  failed.resolve(response({ error: "unauthorized" }, 401));
  await flush();
  assert.equal(feeds.length, count);
  assert.equal(brain.requireAuth, false);
  assert.equal(requests("works/9/units").length, 0, "a stale Work cannot request more pages");
  assert.equal(brain.getIndexedMedia("movie:old"), null);
  assert.equal(brain.getIndexedMedia("series:7").episodes[1][2], progress);
  assert.equal(JSON.parse(state.lastHomeRaw).owner, "household");
  assert.equal(brain.getCachedHome(), state.lastHomeRaw);
  await brain.getFeedRaw("trending", 0);
  assert.equal(requests("feed/trending").length, 2);
});

test("Throw waits for the roster to confirm a switch and never reuses the old viewer's Home", async () => {
  const { start, brain, state, server, actions, handleWsEvent, executeCommand, requests } = shell();
  await start();
  const rosterRead = Promise.withResolvers();
  server.active = sam;
  server.route = req => req.path === "profiles" ? rosterRead.promise :
    req.path === "streams/play" && response({ url: "https://video.test/sam" });
  handleWsEvent(deviceList(sam));
  handleWsEvent(deviceList(sam));
  const event = { type: "play_media", viewer_id: sam, target_device_id: device, media_id: "movie:42", start_secs: 27 };
  handleWsEvent(event);
  handleWsEvent({ ...event, viewer_id: "household", start_secs: 9 });
  executeCommand({ cmd: "set_saved", media_id: "movie:4", saved: true });
  executeCommand({ cmd: "load_home" });
  await flush();
  assert.equal(requests("profiles").length, 2);
  assert.equal(requests("saved").length, 0);
  assert.equal(requests("home").length, 1);
  assert.equal(requests("streams/resolve").length, 0);
  assert.equal(state.lastHomeRaw, "");
  assert.equal(brain.viewer.id, null);
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, reset: true });
  rosterRead.resolve(response(roster(sam)));
  await flush();
  assert.equal(brain.viewer.id, sam);
  assert.deepEqual(requests("streams/play").map(r => [r.headers["X-Velvet-Profile"], r.body.start_secs]), [[sam, 27]]);
});

test("a superseding switch, Stop, or contradictory roster cancels queued remote playback", async () => {
  for (const reason of ["stop", "playback_control", "switch", "mismatch"]) {
    const { start, brain, server, requests, handleWsEvent } = shell();
    await start();
    const first = Promise.withResolvers();
    server.active = sam;
    server.route = req => req.path === "profiles" && requests("profiles").length === 2 && first.promise;
    handleWsEvent(deviceList(sam));
    handleWsEvent({ type: "play_media", viewer_id: sam, media_id: "movie:44", start_secs: 100 });
    if (reason === "switch") {
      server.active = "guest";
      handleWsEvent(deviceList("guest"));
      handleWsEvent(deviceList("guest"));
    } else if (reason !== "mismatch") {
      handleWsEvent({ type: reason, action: "stop", viewer_id: sam });
    }
    first.resolve(response(roster(reason === "mismatch" ? "household" : sam)));
    await flush();
    assert.equal(requests("streams/resolve").length, 0, reason);
    assert.equal(brain.viewer.id, reason === "switch" ? "guest" : reason === "mismatch" ? "household" : sam, reason);
  }
});

test("a transient audience lookup failure is retried by the next room update or bounded timer", async () => {
  for (const byTimer of [true, false]) {
    const { start, brain, server, state, timers, handleWsEvent, requests } = shell();
    await start();
    server.active = sam;
    server.route = req => req.path === "profiles" && requests("profiles").length === 2 && response({}, 503);
    handleWsEvent(deviceList(sam));
    handleWsEvent({ type: "play_media", media_id: "movie:9", viewer_id: sam });
    await flush();
    assert.equal(brain.viewer.id, null);
    assert.equal(state.lastHomeRaw, "");
    assert.equal(requests("streams/resolve").length, 0);
    const retry = state.profileRetry;
    assert.ok(timers.has(retry));
    if (byTimer) timers.get(retry).fn();
    else handleWsEvent(deviceList(sam));
    await flush();
    assert.equal(brain.viewer.id, sam);
    assert.equal(requests("profiles").length, 3);
    assert.equal(requests("streams/resolve").length, 1);
    assert.equal(requests("streams/resolve")[0].headers["X-Velvet-Profile"], sam);
    handleWsEvent(deviceList(sam));
    assert.equal(requests("profiles").length, 3);
    if (!byTimer) assert.ok(!timers.has(retry));
  }
});

test("a persistent roster failure stops retrying and discards an abandoned Throw", async () => {
  const { start, brain, server, state, timers, handleWsEvent, requests } = shell();
  await start();
  server.active = sam;
  server.route = req => req.path === "profiles" && response({}, 503);
  handleWsEvent(deviceList(sam));
  handleWsEvent({ type: "play_media", media_id: "movie:9", viewer_id: sam });
  await flush();
  let delay = 0;
  for (let i = 0; i < 3; i++) {
    const timer = timers.get(state.profileRetry);
    assert.ok(timer.ms > delay);
    delay = timer.ms;
    timer.fn();
    await flush();
  }
  assert.equal(state.profileRetry, 0);
  assert.equal(brain.viewer.id, null);
  server.route = () => null;
  handleWsEvent(deviceList(sam));
  await flush();
  assert.equal(brain.viewer.id, sam);
  assert.equal(requests("streams/resolve").length, 0);
});

test("profile_changed on a personal read reconciles the viewer even without a new device list", async () => {
  const { start, brain, server, requests, executeCommand, feeds } = shell();
  await start();
  server.active = sam;
  server.route = req => req.path === "feed/trending" && response({ error: "profile_changed" }, 409);
  executeCommand({ cmd: "load_feed", feed: "trending" });
  await flush();
  assert.equal(requests("profiles").length, 2);
  assert.equal(brain.viewer.id, sam);
  assert.equal(requests("home").at(-1).headers["X-Velvet-Profile"], sam);
  assert.ok(!feeds.some(f => f.kind === ABI.FeedKind.feed));
});

test("policy edits revalidate profiles and retire stale automatic choices without stopping a playing film", async () => {
  for (const stage of ["streams/resolve", "streams/play"]) {
    const { start, brain, server, player, state, handleWsEvent, requests, actions, el } = shell(sam);
    await start();
    await player.start({ mediaId: "movie:9", url: "https://video.test/9" });
    const pending = Promise.withResolvers();
    server.route = req => req.path === stage && pending.promise;
    handleWsEvent({ type: "play_media", viewer_id: sam, media_id: "movie:44" });
    await flush();
    assert.equal(requests(stage).length, 1);
    handleWsEvent({ type: "profiles_changed" });
    pending.resolve(response({ auto_play: { id: "old", score: 8, cached: true },
      url: "https://video.test/old", lease_id: "old" }));
    await flush();
    assert.equal(requests("profiles").length, 2);
    assert.equal(actions().filter(a => a.action === "profiles" && a.ok).length, 2);
    assert.equal(requests("home").length, 1);
    assert.equal(brain.viewer.id, sam);
    assert.equal(player.active, true);
    assert.equal(player.mediaId, "movie:9");
    assert.equal(el("toast").hidden, true);
    assert.equal(state.fallbackMeta, null);
    assert.equal(requests("streams/play").length, stage === "streams/play" ? 1 : 0);
    assert.equal(requests("streams/release").length, stage === "streams/play" ? 1 : 0);
  }
});

test("an unrelated profile edit preserves a playing episode's in-flight Play Next metadata", async () => {
  const { start, server, requests, state, executeCommand, handleWsEvent } = shell(sam);
  const pending = Promise.withResolvers();
  const media_id = "series:42";
  server.route = req => req.path === "streams/play" ? response({ url: "https://video.test/ep", playback_id: "first" }) :
    req.path === "series/42" && pending.promise;
  await start();
  executeCommand({ cmd: "play_media", media_id, season: 1, episode: 1 });
  await flush();
  assert.equal(requests("series/42").length, 1);
  handleWsEvent({ type: "profiles_changed" });
  pending.resolve(response({ item: { id: media_id, title: "Series" }, active_season: 1,
    episodes: [{ season: 1, episode: 1 }, { season: 1, episode: 2 }] }));
  await flush();
  assert.equal(state.playbackQueueCtx.next_episode.episode, 2);
  executeCommand({ cmd: "play_next_episode", media_id, season: 1, episode: 2, playback_id: "first" });
  await flush();
  assert.deepEqual(requests("streams/play").map(req => req.body.episode), [1, 2]);
});

test("manual and named movie picks outlive profile edits and identify themselves even without season tokens", async () => {
  for (const via of ["manual", "named"]) {
    const { start, server, requests, state, executeCommand, handleWsEvent, player } = shell(sam);
    const lookup = Promise.withResolvers();
    const play = Promise.withResolvers();
    server.route = req => req.path === "streams/resolve" ? lookup.promise : req.path === "streams/play" && play.promise;
    const media_id = "movie:7";
    const chosen = { id: "explicit", direct_url: "https://video.test/file", info_hash: "display-only", score: 0 };
    await start();
    executeCommand(via === "manual" ? { cmd: "fetch_streams", media_id, request_id: 3 } :
      { cmd: "play_media", media_id, stream_id: chosen.id });
    await flush();
    handleWsEvent({ type: "profiles_changed" });
    lookup.resolve(response({ candidates: [chosen] }));
    await flush();
    if (via === "manual") {
      const resolve_id = state.resolvedSources.resolveId;
      handleWsEvent({ type: "profiles_changed" });
      await flush();
      executeCommand({ cmd: "play_stream", resolve_id, stream_id: chosen.id });
      await flush();
    }
    const [req] = requests("streams/play");
    assert.equal(req.body.direct_url, chosen.direct_url);
    assert.equal(req.body.season_choice, undefined);
    assert.equal(req.body.manual_choice, true);
    handleWsEvent({ type: "profiles_changed" });
    play.resolve(response({ url: chosen.direct_url, playback_id: "manual" }));
    await flush();
    assert.equal(player.playbackId, "manual");
    assert.equal(player.active, true);
  }
});

test("a delayed or malformed Resume cannot replace another viewer's playback or interrupt a valid resolve", async () => {
  const { start, server, requests, player, state, executeCommand, handleWsEvent } = shell("viewer:alex");
  await start();
  const resume = { type: "play_media", viewer_id: "viewer:alex", target_device_id: device,
    media_id: "movie:42", start_secs: 275 };
  await executeCommand(select(sam, "viewer:alex"));
  await player.start({ mediaId: "movie:7", url: "https://video.test/7" });
  const pending = Promise.withResolvers();
  server.route = req => req.path === "streams/resolve" ? pending.promise :
    req.path === "streams/play" && response({ url: "https://video.test/8" });
  handleWsEvent({ ...resume, viewer_id: sam, media_id: "movie:8", start_secs: 44 });
  await flush();
  const gen = state.playGen;
  for (const viewer_id of ["viewer:alex", "guest", "household", "", null, false, 0, [sam], {}, sam + "\n"]) {
    handleWsEvent({ ...resume, viewer_id });
  }
  executeCommand({ ...resume, cmd: "play_media" });
  executeCommand({ ...resume, cmd: "play_stream", url: "https://video.test/old" });
  await flush();
  assert.equal(state.playGen, gen);
  assert.equal(player.mediaId, "movie:7");
  assert.equal(player.active, true);
  assert.equal(requests("streams/resolve").length, 1);
  assert.equal(requests("streams/play").length, 0);
  pending.resolve(response({ auto_play: { id: "valid", cached: true, score: 9 } }));
  await flush();
  assert.deepEqual(requests("streams/play").map(r => [r.body.media_id, r.body.start_secs, r.headers["X-Velvet-Profile"]]),
    [["movie:8", 44, sam]]);
  assert.equal(player.mediaId, "movie:8");
});

test("a direct stream with a hash registers the chosen URL without a debrid lookup", async () => {
  const { start, requests, handleWsEvent, server } = shell(sam);
  const direct = { id: "direct", direct_url: "https://video.test/chosen", info_hash: "a".repeat(40), cached: true, score: 9 };
  server.route = req => req.path === "streams/resolve" ? response({ auto_play: direct }) :
    req.path === "streams/play" && response({ direct_url: direct.direct_url, playback_id: "direct-play" });
  await start();
  handleWsEvent({ type: "play_media", media_id: "movie:7", start_secs: 9, viewer_id: sam });
  await flush();
  const [play] = requests("streams/play");
  assert.equal(play.headers["X-Velvet-Profile"], sam);
  assert.equal(play.body.direct_url, direct.direct_url);
  assert.equal(play.body.stream_id, direct.id);
  assert.equal(play.body.manual_choice, undefined);
  assert.equal(play.body.info_hash, undefined);
  assert.equal(play.body.candidate, undefined);
});

test("Play accepts matching raw viewer IDs including Guest and Unicode, or a legacy omission", async () => {
  for (const id of ["household", "guest", sam, "viewer:zoë"]) {
    const { start, requests, handleWsEvent, server } = shell(id);
    server.route = req => req.path === "streams/play" && response({ url: "https://video.test/1" });
    await start();
    const event = { type: "play_media", media_id: "movie:7", start_secs: 9 };
    handleWsEvent({ ...event, viewer_id: id === "household" ? "guest" : "household" });
    handleWsEvent({ ...event, viewer_id: "utf8:viewer%3Azo%C3%AB" });
    handleWsEvent({ ...event, viewer_id: null });
    await flush();
    assert.equal(requests("streams/resolve").length, 0);
    for (const ev of [{ ...event, viewer_id: id }, event]) {
      handleWsEvent(ev);
      await flush();
    }
    const header = id === "viewer:zoë" ? "utf8:viewer%3Azo%C3%AB" : id;
    assert.deepEqual(requests("streams/play").map(r => r.headers["X-Velvet-Profile"]), [header, header]);
  }
});

test("a pending Play cannot resume under a fresh audience binding, even if the same ID returns", async () => {
  for (const stage of ["streams/resolve", "streams/play"]) {
    const { start, requests, server, brain, player, handleWsEvent } = shell(sam);
    await start();
    const pending = Promise.withResolvers();
    server.route = req => req.path === stage && pending.promise;
    handleWsEvent({ type: "play_media", viewer_id: sam, media_id: "movie:7" });
    await flush();
    assert.equal(requests(stage).length, 1);
    // A reconnect can invalidate the binding before the shell resets its playback generation.
    brain.setViewer(null);
    brain.setViewer(sam);
    pending.resolve(response({ auto_play: { id: "old", cached: true, score: 9 },
      url: "https://video.test/old", lease_id: "old" }));
    await flush();
    assert.equal(player.active, false);
    assert.equal(requests("streams/play").length, stage === "streams/play" ? 1 : 0);
    assert.deepEqual(requests("streams/release").map(r => r.body.lease_id), stage === "streams/play" ? ["old"] : []);
  }
});

test("a switch while resolving or launching never starts the old episode or strands its lease", async () => {
  for (const stage of ["media/series%3A42", "streams/resolve", "streams/play"]) {
    const { start, server, requests, player, executeCommand, state } = shell();
    await start();
    const pending = Promise.withResolvers();
    server.route = req => req.path === stage && pending.promise;
    executeCommand({ cmd: "play_media", media_id: radar.media_id, season: 2, episode: 3 });
    await flush();
    assert.equal(requests(stage).length, 1, stage);
    await executeCommand(select(sam));
    pending.resolve(response({ id: radar.media_id, title: "Old show", auto_play: { id: "old", cached: true, score: 1 },
      lease_id: "late", url: "https://video.test/old" }));
    await flush();
    executeCommand({ cmd: "play_next_episode", media_id: radar.media_id, season: 2, episode: 4, playback_id: "old" });
    await flush();
    assert.equal(requests("streams/resolve").length, stage === "media/series%3A42" ? 0 : 1);
    assert.equal(requests("streams/play").length, stage === "streams/play" ? 1 : 0);
    assert.equal(player.active, false);
    assert.equal(state.playbackQueueCtx, null);
    assert.deepEqual(requests("streams/release").map(r => [r.body.lease_id, r.headers["X-Velvet-Profile"],
      r.headers["X-Velvet-Device"], r.origin]), stage === "streams/play" ? [["late", undefined, device, address]] : []);
  }
});

test("the resolved work mode and profile language drive real track choices on auto, manual and backup play", async () => {
  const cases = [
    { mode: "dub", target: "en", expect: 2, via: "backup" },
    { mode: "original", target: "ja", expect: 0, profile: "original" },
    { mode: "dual", target: "fr", expect: 3, via: "manual" },
    { mode: "sub", target: "ja", expect: 0, profile: "fr" },
    { mode: "original", target: "es", expect: 4, profile: "es" },
    { profile: "fr", expect: 3 },
    { profile: "original", expect: 0 },
    { profile: "device_default", locale: "es-MX", expect: 4 },
    { profile: "device_default", expect: 2 },
  ];
  for (const row of cases) {
    const { start, brain, state, server, player, requests, executeCommand } = shell(sam, row.locale);
    const primary = { id: "best", score: 10, cached: true };
    const backup = { id: "backup", score: 8, cached: true };
    const profile = row.profile || "original";
    server.route = req => {
      if (req.path === "playback/prefs") return response({ audio_lang: profile, subtitle_lang: "fr" });
      if (req.path === "streams/resolve") return response({
        candidates: [primary, backup], auto_play: row.via === "manual" ? null : primary,
        auto_fallback_indices: [1], audio_mode: row.mode, preferred_audio_lang: row.target,
        preferred_subtitle_lang: row.mode ? "es" : undefined,
      });
      if (req.path === "streams/play") return row.via === "backup" && req.body.stream_id === "best" ?
        response({}, 502) : response({ direct_url: "https://video.test/play", playback_id: "p" });
    };
    await start();
    brain._indexMediaItem({ id: "movie:44", title: "Movie", original_language: "ja" });
    const video = player.video;
    video.audioTracks = ["jpn", "eng", "en-US", "fre", "spa"].map((language, index) =>
      ({ language, enabled: index === (row.expect === 0 ? 4 : 0), kind: index === 1 ? "commentary" : "main" }));
    executeCommand({ cmd: "play_media", media_id: "movie:44" });
    await flush();
    if (row.via === "manual") {
      executeCommand({ cmd: "play_stream", resolve_id: state.resolvedSources.resolveId, stream_id: "backup" });
      await flush();
    }
    const tag = JSON.stringify(row);
    const req = requests("streams/resolve")[0].body;
    assert.equal(req.audio_mode, undefined, tag);
    assert.equal(req.original_language, "ja", tag);
    assert.equal(req.preferred_audio_lang, profile === "original" ? undefined :
      profile === "device_default" ? (row.locale ? "es" : "en") : profile, tag);
    assert.equal(req.preferred_subtitle_lang, "fr", tag);
    assert.equal(requests("streams/play").at(-1).body.stream_id, row.via ? "backup" : "best", tag);
    assert.equal(requests("streams/play").at(-1).body.manual_choice, row.via === "manual" ? true : undefined, tag);
    assert.equal(player.active, true, tag);
    assert.equal(new URLSearchParams(requests("streams/p/tracks")[0].search).get("preferred_subtitle_lang"),
      row.mode ? "es" : "fr", tag);
    video.loadedmetadataHandler();
    video.playingHandler();
    assert.deepEqual(video.audioTracks.map(t => t.enabled), video.audioTracks.map((_, i) => i === row.expect), tag);
  }
});

test("Dual falls back to the original with translated dialogue, ahead of an unrelated default dub", async () => {
  const { start, player } = shell(sam);
  await start();
  const video = player.video;
  video.audioTracks = [{ language: "eng", enabled: true }, { language: "jpn", enabled: false }];
  await player.start({ mediaId: "movie:44", url: "https://video.test/dual",
    languages: { mode: "dual", audio: "fr", original: "ja", subtitle: "es" } });
  player.manifest = { subtitles: [{ lang: "es", origin: "embedded", label: "Spanish dialogue" }] };
  video.loadedmetadataHandler();
  assert.deepEqual(video.audioTracks.map(t => t.enabled), [false, true]);
  video.audioTracks.push({ language: "fra", enabled: false });
  video.playingHandler();
  assert.deepEqual(video.audioTracks.map(t => t.enabled), [false, false, true]);
  player.selectAudio(0);
  video.playingHandler();
  assert.deepEqual(video.audioTracks.map(t => t.enabled), [true, false, false]);
});

test("a promoted automatic row preserves its own season proof, never a different file's choice", async () => {
  const { start, server, player, requests, executeCommand } = shell(sam);
  const pick = { id: "copy", cached: true, score: 5, info_hash: "hash", debrid_provider: "catalog",
    file_idx: 1, filename: "s1e1.mkv", size_bytes: 42 };
  server.route = req => {
    if (req.path === "streams/resolve") return response({
      candidates: [{ ...pick, file_idx: 3 }, pick], auto_play: pick, auto_fallback_indices: [],
      season_plan: { work_id: 1, remembered: { pin_id: 2, revision: 3 }, sources: [
        { index: 0, choice: "other" }, { index: 1, choice: "pinned", remembered: true },
      ] },
    });
    if (req.path === "streams/play") return response({ direct_url: "https://video.test/unverified" });
  };
  await start();
  executeCommand({ cmd: "play_media", media_id: "series:44", season: 1, episode: 1 });
  await flush();
  const [play] = requests("streams/play");
  assert.equal(play.body.season_choice, "pinned");
  assert.equal(play.body.manual_choice, undefined);
  assert.equal(player.active, false, "the unconfirmed pin must not play");
});

test("late track metadata resolves known languages, fences stale captions and respects the viewer's manual choice", async () => {
  const { start, server, player, requests } = shell(sam);
  const path = "streams/track-race/tracks";
  const opts = { mediaId: "movie:1", url: "https://video.test/a", playbackId: "track-race",
    languages: { mode: "dub", audio: "es", subtitle: "fr" } };
  const manifest = { audio_tracks: [{ index: 0, lang: "ja" }, { index: 1, lang: "es" }], subtitles: [] };
  const applied = [];
  player.captions = { resetForPlayback() {}, applyManifest(m) { applied.push(m.audio_index); } };
  const older = Promise.withResolvers();
  server.route = req => {
    if (req.path !== path) return null;
    if (requests(path).length === 1) return older.promise;
    return response({ ...manifest, audio_index: Number(new URLSearchParams(req.search).get("audio_index")) });
  };
  await start();
  const video = player.video;
  video.audioTracks = [{ enabled: true, language: "jpn" }, { enabled: false, language: "es" }];
  await player.start(opts);
  video.loadedmetadataHandler();
  await flush();
  assert.deepEqual(applied, [1]);
  assert.equal(requests(path).length, 2);
  assert.equal(requests(path)[1].headers["X-Velvet-Profile"], sam);
  assert.equal(new URLSearchParams(requests(path)[1].search).get("audio_index"), "1");
  older.resolve(response({ ...manifest, audio_index: 0 }));
  await flush();
  assert.deepEqual(applied, [1]);
  player.selectAudio("0");
  video.playingHandler();
  await flush();
  assert.deepEqual(applied, [1, 0]);
  assert.equal(video.audioTracks[0].enabled, true);
  player.selectAudio("1");
  player.selectAudio("0");
  await flush();
  assert.equal(applied.at(-1), 0, "a pending refresh for 1 cannot outlive the switch back to 0");
  video.audioTracks = [{ enabled: true }, { enabled: false }];
  await player.start(opts);
  video.loadedmetadataHandler();
  await flush();
  assert.equal(video.audioTracks[1].enabled, true, "aligned metadata can fill in missing language tags");
  assert.equal(applied.at(-1), 1);
  const before = requests(path).length;
  video.audioTracks = [{ enabled: true, language: "es" }, { enabled: false, language: "ja" }];
  await player.start(opts);
  video.loadedmetadataHandler();
  await flush();
  assert.equal(requests(path).length, before + 1, "the player reuses a matching default");
});

test("unsupported, untagged and mismatched audio tracks leave the original sound intact", async () => {
  const { start, player } = shell(sam);
  await start();
  const opts = { url: "https://video.test/a", languages: { mode: "dual", audio: "es" } };
  const video = player.video;
  for (const audio of [undefined, [], [{ enabled: true, language: "ja" }, Object.freeze({ enabled: false, language: "es" })],
    [{ enabled: true }, { enabled: false }], [{ enabled: true, language: "ja" }, { enabled: false, language: "fr" }]]) {
    video.audioTracks = audio;
    await player.start(opts);
    player.manifest = { audio_tracks: [{ index: 1, lang: "es" }] };
    video.loadedmetadataHandler();
    video.playingHandler();
    assert.equal(player.active, true);
    if (audio?.length) assert.deepEqual(audio.map(t => t.enabled), [true, false]);
  }
  Object.defineProperty(video, "audioTracks", { get() { throw new TypeError("unsupported"); } });
  await player.start(opts);
  video.loadedmetadataHandler();
  player.selectAudio("0");
  assert.equal(player.active, true);
});

test("late progress and outcomes keep their originating viewer and never cross Brain targets", async () => {
  const { start, brain, player, requests, intervals, executeCommand, connectBrain } = shell();
  await start();
  const playback = { mediaId: "series:42", season: 2, episode: 5, url: "https://video.test/episode" };
  await player.start(playback);
  const origin = player.viewer;
  const firstTimer = intervals[0];
  await executeCommand(select(sam));
  const payload = { media_id: playback.mediaId, season: 2, episode: 5, position_secs: 153 };
  await brain.postProgress(payload, true, origin);
  await brain.postPlaybackOutcome({ media_id: playback.mediaId, result: "ok" }, origin);
  assert.equal(brain.getIndexedMedia(playback.mediaId), null);
  assert.deepEqual(requests("progress").map(r => r.headers["X-Velvet-Profile"]), ["household", "household"]);
  assert.deepEqual(requests("progress").map(r => r.body.viewer_id), ["household", "household"]);
  assert.equal(requests("playback/outcome")[0].headers["X-Velvet-Profile"], "household");
  assert.equal(requests("playback/outcome")[0].body.viewer_id, "household");
  await brain.getDirectTracks("old", { viewer: origin });
  await brain.fetchDirectVtt("/api/v1/streams/old/subs/9.vtt", 1, undefined, origin);
  for (const path of ["streams/old/tracks", "streams/old/subs/9.vtt"]) {
    assert.equal(requests(path)[0].headers["X-Velvet-Profile"], "household");
  }
  await player.start(playback);
  firstTimer();
  assert.equal(requests("progress").length, 2);
  intervals[1]();
  assert.equal(requests("progress").at(-1).headers["X-Velvet-Profile"], sam);
  assert.equal(requests("progress").at(-1).body.viewer_id, sam);
  await connectBrain("http://elsewhere.test:7420");
  const count = requests("progress").length;
  await brain.postProgress(payload, true, origin);
  await brain.postPlaybackOutcome({ result: "ok" }, origin);
  assert.equal(requests("progress").length, count);
  assert.equal(requests("playback/outcome").length, 1);
});

test("audience changes during a profile POST wait for the authoritative result", async () => {
  const { start, server, brain, requests, handleWsEvent, executeCommand } = shell();
  await start();
  const pending = Promise.withResolvers();
  server.route = req => req.path === "profiles/select" && pending.promise;
  const selecting = executeCommand(select(sam));
  server.active = "viewer:alex";
  handleWsEvent(deviceList(sam));
  handleWsEvent(deviceList(server.active));
  assert.equal(requests("profiles").length, 1);
  pending.resolve(response(roster(sam)));
  await selecting;
  await flush();
  assert.equal(requests("profiles").length, 2);
  assert.equal(brain.viewer.id, "viewer:alex");
});

test("the player exposes Watching between Sources and Stop when profiles are available", () => {
  const { el, bindInput, pointers, renderPlayback } = shell();
  bindInput();
  renderPlayback({ has_profiles: true, has_chapters: true, osd_control: 7 });
  const pills = el("osd-pills");
  assert.deepEqual(pills.children.map(row => +row.dataset.i), [1, 2, 3, 6, 4, 7, 5]);
  const watching = pills.children[5];
  assert.equal(watching.textContent, "Watching");
  assert.match(watching.className, /focused/);
  el("stage").clickHandler({ target: watching });
  assert.deepEqual(pointers.pop(), [ABI.PointerKind.click, ABI.FocusZone.playback_osd, 7]);
  renderPlayback({ osd_control: 4 });
  assert.deepEqual(pills.children.map(row => +row.dataset.i), [1, 2, 3, 4, 5]);
});

test("the choice window keeps focus, marks selection separately, and points at absolute indices", () => {
  const { el, bindInput, pointers, renderOverlays } = shell();
  bindInput();
  const click = target => el("stage").clickHandler({ target });
  const rows = Array.from({ length: 18 }, (_, index) => ({
    index, label: "Viewer " + index, focused: index === 16, selected: index === 13,
  }));
  const choice = { title: "Watching", subtitle: "Choose a profile", rows, pending: false };
  renderOverlays({ choice });
  assert.equal(el("modal-choice").hidden, false);
  assert.equal(el("choice-title").textContent, "Watching");
  const list = el("choice-rows");
  assert.deepEqual(list.children.map(r => +r.dataset.i), [11, 12, 13, 14, 15, 16, 17]);
  assert.equal(list.children[2].children[1].textContent, "Selected");
  assert.match(list.children[5].className, /focused/);
  assert.doesNotMatch(list.children[2].className, /focused/);
  renderOverlays({ choice: { ...choice, total: 18, rows: rows.slice(11, 17).map(row => ({
    ...row, color: row.focused ? "bottle" : "unknown",
  })) } });
  assert.equal(list.children[0].children[0].className, "option-label");
  assert.equal(list.children[5].children[0].attributes["data-dye"], "bottle");
  assert.match(el("choice-hints").textContent, /17 of 18/);
  click(list.children[5].children[0]);
  assert.deepEqual(pointers.pop(), [ABI.PointerKind.click, ABI.FocusZone.post_episode_actions + 1, 16]);
  renderOverlays({ choice: { title: "Radar", rows: [{ index: 6, label: "Stop", focused: true }] } });
  assert.ok(el("choice-subtitle").hidden);
  click(list.children[0]);
  assert.deepEqual(pointers.pop(), [ABI.PointerKind.click, ABI.FocusZone.post_episode_actions + 1, 6]);
  renderOverlays({ choice: { ...choice, pending: true } });
  assert.equal(list.attributes["aria-busy"], "true");
  click(list.children[5]);
  assert.equal(pointers.length, 0);
  renderOverlays({ choice: null });
  assert.ok(el("modal-choice").hidden);
  assert.equal(list.children.length, 0);
});

test("the drawer, dynamic Newly Ready tab and detail Radar action use supplied labels and positions", () => {
  const { el, renderChrome, renderBrowse, renderDetail } = shell();
  renderChrome({ drawer_items: [
    { id: ABI.Section.movies, label: "Movies", active: true },
    { id: ABI.Section.library, label: "Library" },
    { id: ABI.Section.settings, label: "Settings" }, { id: ABI.DRAWER_PROFILE_ID, profile: true, label: "Watching · <Sam>" },
  ] });
  const profile = el("drawer-nav").children.at(-1);
  assert.match(profile.className, /minor/);
  assert.equal(profile.firstChild.textContent, "Watching · <Sam>");
  assert.deepEqual(profile.dataset, { z: String(ABI.FocusZone.drawer), i: "3" });
  const libItem = el("drawer-nav").children[1];
  assert.doesNotMatch(libItem.className, /minor/);
  assert.equal(libItem.textContent, "Library");
  const tabs = ["Continue Watching", "Newly Ready", "Trending"].map((label, id) => ({ label, id }));
  renderBrowse({ tabs, tab: 1 });
  const ready = el("tab-bar").children[1];
  assert.equal(ready.textContent, "Newly Ready");
  assert.match(ready.className, /active/);
  assert.deepEqual(ready.dataset, { z: String(ABI.FocusZone.top_tabs), i: "1" });
  const libTabs = ["All", "Movies", "TV Shows"].map((label, id) => ({ label, id }));
  renderBrowse({ tabs: libTabs, tab: 0, library_sort: "az", library_sort_label: "A–Z", library_sort_focused: true });
  const sortPill = el("tab-bar").children[3];
  assert.equal(sortPill.textContent, "Sort: A–Z");
  assert.match(sortPill.className, /tab-sort.*focused/);
  assert.deepEqual(sortPill.dataset, { z: String(ABI.FocusZone.top_tabs), i: "3" });
  const detail = { item: { title: "A film" }, actions: [{ id: "play", label: "Play" }, { id: "radar", label: "Radar" }] };
  renderDetail({ ...detail, radar_summary: "Looking for a copy" });
  assert.deepEqual(el("detail-actions").children[1].dataset, { z: String(ABI.FocusZone.detail_actions), i: "1" });
  assert.equal(el("detail-radar-summary").textContent, "Looking for a copy");
  renderDetail(detail);
  assert.ok(el("detail-radar-summary").hidden);
  assert.doesNotMatch(el("detail-actions").children[1].className, /full-row/);
  renderDetail({ ...detail, actions: [detail.actions[0], { id: "toggle_saved", label: "Save" }, detail.actions[1]] });
  assert.match(el("detail-actions").children[2].className, /full-row/);
});

test("Guest empty states explain that progress, history and saved titles need a profile", () => {
  const { state, frame, el, renderBrowse } = shell();
  function empty(section, tab, guest = true, options = {}) {
    frame.section = section;
    const labels = section === ABI.Section.saved ? ["All", "Movies", "TV Shows", "Anime"]
      : ["Continue Watching", "Newly Ready", "Trending", "Popular", "Genres", "Lists", "History"];
    const tabs = labels.map((label, id) => ({ id, label }));
    state.snapshots.browse = { guest, tab, tabs, initial_loaded: true, ...options };
    renderBrowse(state.snapshots.browse);
    return [el("empty-title").textContent, el("empty-body").textContent].join(" ");
  }
  for (const tab of [0, 6]) {
    assert.match(empty(ABI.Section.movies, tab), /Guest.*Switch profiles.*keep your place and watch history/);
  }
  for (const tab of [0, 2]) {
    assert.match(empty(ABI.Section.saved, tab), /Guest.*Switch profiles.*save titles/);
  }
  assert.doesNotMatch(empty(ABI.Section.movies, 5), /Guest|wait for you/);
  assert.match(empty(ABI.Section.movies, 0, false), /wait for you/);
  assert.match(empty(ABI.Section.saved, 0, false), /Choose Save/);
  assert.match(empty(ABI.Section.saved, 0, true, { loading: true }), /Loading/);
  assert.match(empty(ABI.Section.movies, 6, true, { failed: true }), /try again/);
});

test("episode header chips send reserved pointer indices, follow focus, and Guest has no mark actions", () => {
  const { state, frame, el, bindInput, pointers, renderSeries, applyFrameBlock } = shell();
  bindInput();
  const series = {
    item: { title: "Our show", saved: true }, episodes: [{ episode: 1, title: "Opening" }],
    ep_focus: "radar", episode_idx: 0, radar_label: "Radar", radar_summary: "Watching for new episodes",
  };
  state.snapshots.series = series;
  frame.screen_mode = ABI.ScreenMode.series_detail;
  frame.focus_zone = ABI.FocusZone.series_episodes;
  renderSeries(series);
  applyFrameBlock(true);
  assert.match(el("series-radar-chip").className, /focused/);
  assert.equal(el("series-radar-summary").textContent, series.radar_summary);
  for (const name of ["radar", "save", "mark-season"]) {
    const chip = el("series-" + name + "-chip");
    assert.equal(chip.hidden, false);
    el("stage").clickHandler({ target: chip });
  }
  assert.deepEqual(pointers, [65533, 65534, 65535].map(i => [ABI.PointerKind.click, ABI.FocusZone.series_episodes, i]));
  assert.ok(el("series-episodes").firstChild.querySelector(".ep-mark-chip"));
  renderSeries({ ...series, guest: true, radar_label: null, radar_summary: null });
  for (const id of ["series-save-chip", "series-mark-season-chip", "series-radar-chip", "series-radar-summary"]) assert.ok(el(id).hidden, id);
  assert.equal(el("series-episodes").firstChild.querySelector(".ep-mark-chip"), null);
});

test("while a new Home is pending the wall, hero, search and old preferences are empty", async () => {
  const { start, brain, state, el, player, server, renderHero, executeCommand } = shell(sam);
  await start();
  const pending = Promise.withResolvers();
  const old = element();
  state.gridCards = [old];
  state.gridSigs = ["old"];
  state.gridArt = [{}];
  el("wall-grid").appendChild(old);
  el("search-grid").appendChild(element());
  el("search-input").value = "old query";
  renderHero({ item: { title: "Old title" } });
  const appearance = { default_mode: "off", style: "old" };
  state.captions = { setAppearance(patch) { Object.assign(appearance, patch); } };
  server.route = req => req.path === "home" ? pending.promise : req.path === "playback/prefs" && response({}, 503);
  const switching = executeCommand(select("household", sam));
  await flush();
  assert.equal(brain.viewer.id, "household");
  assert.equal(brain.getCachedHome(), null);
  assert.equal(state.lastHomeRaw, "");
  assert.equal(el("hero-title").textContent, "");
  assert.equal(el("wall-grid").children.length, 0);
  assert.equal(el("search-grid").children.length, 0);
  assert.equal(el("search-input").value, "");
  assert.equal(player.preferredSubLang, "device_default");
  assert.equal(appearance.default_mode, "on");
  assert.equal(appearance.style, "minimal");
  pending.resolve(response({ rails: [] }));
  await switching;
});

test("a changed Brain at the same address resets the viewer and rejects late work for the old Brain", async () => {
  const { start, server, player, connectBrain, brain, requests, actions, state } = shell(sam);
  await start();
  const previous = brain.viewer;
  const pending = Promise.withResolvers();
  await player.start({ mediaId: "movie:32", url: "https://video.test/1", leaseId: "old-brain-lease" });
  server.id = "brain-two";
  server.route = req => req.path === "profiles" && pending.promise;
  const connecting = connectBrain(address);
  // The health and identity proofs have not yet returned.
  await brain.postProgress({ media_id: "movie:32", position_secs: 31 }, true, previous);
  await brain.postPlaybackOutcome({ media_id: "movie:32", result: "ok" }, previous);
  assert.equal(requests("playback/outcome").length, 0);
  await flush();
  assert.equal(player.active, false);
  assert.equal(requests("profiles").at(-1).headers["X-Velvet-Profile"], undefined);
  assert.equal(requests("progress").length, 0);
  assert.equal(requests("streams/release").length, 0);
  assert.equal(state.lastHomeRaw, "");
  pending.resolve(response(roster(sam)));
  await connecting;
  assert.equal(actions().at(-2).reset, true);
  assert.notEqual(brain.viewer, previous);
  assert.equal(brain.viewer.brainId, server.id);
  assert.equal(requests("home").length, 2);
});

test("a delayed Up Next command can't replace a new session of the same show", async () => {
  const { start, player, state, requests, executeCommand } = shell(sam);
  await start();
  await player.start({ mediaId: radar.media_id, url: "https://video.test/1", playbackId: "new", season: 1, episode: 7 });
  state.playbackQueueCtx = { series_id: radar.media_id, playback_id: "new" };
  const next = { cmd: "play_next_episode", media_id: radar.media_id, season: 1, episode: 8 };
  executeCommand({ ...next, playback_id: "old" });
  executeCommand({ ...next, playback_id: "new", viewer_id: "household" });
  executeCommand({ ...next, playback_id: "new", viewer_id: null });
  await flush();
  assert.equal(requests("streams/resolve").length, 0);
  executeCommand({ ...next, playback_id: "new" });
  await flush();
  assert.equal(requests("streams/resolve").length, 1);
  assert.equal(requests("streams/resolve")[0].headers["X-Velvet-Profile"], sam);
});

// ---------------------------------------------------------------------------
// PIN lock, kids badges and blocked content (Issue #39 phases 2-3)
// ---------------------------------------------------------------------------

const lockedRoster = active_id => ({
  active_id, default_id: "household", parental_pin_configured: true, parental_pin_length: 6,
  profiles: [
    { id: "household", name: "Everyone", color: "oxblood", unrated_policy: "allow", source_policy: { allow_external_sources: true, allow_catalog_search: true } },
    { id: sam, name: "Sam", color: "bottle", pin_required: true, pin_length: 5, policy_rev: 3 },
    { id: "profile:kid", name: "Robin", color: "teal", is_kids: true, max_maturity: "tv_y7", unrated_policy: "block" },
    { id: "profile:teen", name: "Jo", source_policy: { allow_external_sources: false, allow_catalog_search: true } },
    { id: "guest", name: "Guest", pin_length: 5 },
  ],
});
const failure = (status, body, retryAfter) => ({
  ok: false, status, headers: { get: name => (name === "Retry-After" && retryAfter != null ? String(retryAfter) : null) },
  text: async () => JSON.stringify(body),
});

test("profiles carry kids, lock and restriction flags additively to the engine", async () => {
  const { start, server, actions } = shell("profile:kid");
  server.route = req => req.path === "profiles" && response(lockedRoster("profile:kid"));
  await start();
  const [reply] = actions();
  assert.equal(reply.parental_pin_configured, true);
  assert.equal(reply.parental_pin_length, 6);
  assert.equal(reply.active_restricted, true);
  assert.deepEqual(reply.profiles, [
    { id: "household", name: "Everyone", color: "oxblood" },
    { id: sam, name: "Sam", color: "bottle", pin_required: true, pin_length: 5 },
    { id: "profile:kid", name: "Robin", color: "teal", is_kids: true, restricted: true },
    { id: "profile:teen", name: "Jo", restricted: true },
    { id: "guest", name: "Guest" },
  ]);
});

test("a PIN select posts the digits once, and Brain refusals map to engine PIN replies without switching", async () => {
  const { start, server, requests, brain, actions, executeCommand } = shell();
  await start();
  const replies = [
    failure(403, { code: "PIN_REQUIRED", error: "PIN required", pin_length: 6 }),
    failure(403, { code: "PIN_INVALID", error: "Wrong PIN", attempts_left: 2 }),
    failure(429, { code: "PIN_LOCKED", error: "Locked", attempts_left: 0 }, 90),
    failure(429, { code: "PIN_LOCKED", error: "Locked" }),
  ];
  server.route = req => req.path === "profiles/select" && replies.shift();
  await executeCommand(select(sam));
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, pin_error: "required", pin_length: 6 });
  await executeCommand({ ...select(sam), pin: "12345" });
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, pin_error: "invalid", attempts_left: 2 });
  await executeCommand({ ...select(sam), pin: "54321" });
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, pin_error: "locked", retry_after: 90, attempts_left: 0 });
  await executeCommand({ ...select(sam), pin: "99999" });
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false, pin_error: "locked", retry_after: 30 });
  assert.equal(brain.viewer.id, "household");
  const bodies = requests("profiles/select").map(c => c.body);
  assert.equal(bodies[0].pin, undefined);
  assert.deepEqual(bodies.slice(1).map(b => b.pin), ["12345", "54321", "99999"]);
  // Only Brain's tagged 429 locks the keypad, as on Android: an untagged 423/429 or a mismatched code is ordinary.
  for (const reply of [failure(423, { code: "PIN_LOCKED" }), failure(423, { error: "Locked" }, 30),
    failure(429, { error: "Too many requests" }, 30), failure(403, { code: "PIN_LOCKED" })]) {
    server.route = req => req.path === "profiles/select" && reply;
    await executeCommand({ ...select(sam), pin: "13579" });
    assert.deepEqual(actions().at(-1), { action: "profiles", ok: false });
  }
  // Success switches as before, and a non-PIN 403 stays an ordinary failure.
  server.route = req => req.path === "profiles/select" && req.body.pin !== "24680" && failure(403, { code: "FORBIDDEN" });
  await executeCommand({ ...select(sam), pin: "11111" });
  assert.deepEqual(actions().at(-1), { action: "profiles", ok: false });
  await executeCommand({ ...select(sam), pin: "24680" });
  assert.equal(brain.viewer.id, sam);
  assert.ok(!JSON.stringify(actions()).includes("24680"), "the PIN never reaches the engine feed");
});

for (const [label, reply, expected] of [
  ["PIN_INVALID", () => failure(403, { code: "PIN_INVALID", error: "Wrong PIN", attempts_left: 2, pin_length: 5 }),
    { action: "profiles", ok: false, pin_error: "invalid", attempts_left: 2, pin_length: 5 }],
  ["PIN_LOCKED", () => failure(429, { code: "PIN_LOCKED", error: "Locked", attempts_left: 0 }, 90),
    { action: "profiles", ok: false, pin_error: "locked", retry_after: 90, attempts_left: 0 }],
]) {
  test(`a roster refresh queued during a failing PIN select still settles the keypad (${label})`, async () => {
    const { start, server, handleWsEvent, brain, executeCommand, actions, requests } = shell();
    await start();
    const pending = Promise.withResolvers();
    server.route = req => req.path === "profiles/select" && pending.promise;
    const before = requests("profiles").length;
    const selecting = executeCommand({ ...select(sam), pin: "12345" });
    handleWsEvent({ type: "profiles_changed" });
    pending.resolve(reply());
    await selecting;
    await flush();
    const replies = actions().filter(a => a.action === "profiles");
    const failed = replies.findIndex(a => a.pin_error);
    assert.ok(failed >= 0, "the PIN failure reaches the engine instead of leaving Checking… up");
    assert.deepEqual(replies[failed], expected);
    assert.equal(replies.filter(a => a.pin_error).length, 1);
    // The queued roster read still runs, after the keypad has its answer.
    assert.equal(requests("profiles").length, before + 1);
    assert.ok(replies.slice(failed + 1).some(a => a.ok), "the queued roster lands after the PIN reply");
    assert.equal(brain.viewer.id, "household");
    assert.ok(!JSON.stringify(actions()).includes("12345"));
  });
}

test("blocked titles show a calm toast instead of a retry error", async () => {
  const { start, server, el, executeCommand } = shell();
  await start();
  server.route = req => /^(series|works|streams)/.test(req.path) &&
    failure(403, { code: "CONTENT_BLOCKED", error: req.path.startsWith("series") ? "" : "Not on Robin’s profile." });
  await executeCommand({ cmd: "load_series", tmdb_id: 7 });
  await flush();
  assert.equal(el("toast").textContent, "Not available on this profile.");
  assert.equal(el("toast").hidden, false);
  await executeCommand({ cmd: "load_work", work_id: 9 });
  await flush();
  assert.equal(el("toast").textContent, "Not on Robin’s profile.");
  el("toast").textContent = "";
  await executeCommand({ cmd: "play_media", media_id: "movie:7", title: "Night" });
  await flush();
  await flush();
  assert.equal(el("toast").textContent, "Not on Robin’s profile.");
});

test("profile rows show Kids and lock badges, and the PIN keypad renders counts only", () => {
  const { el, bindInput, pointers, renderOverlays } = shell();
  bindInput();
  const click = target => el("stage").clickHandler({ target });
  renderOverlays({ choice: { title: "Who’s watching?", rows: [
    { index: 0, label: "Everyone", selected: true, focused: false },
    { index: 1, label: "Sam", color: "bottle", locked: true, focused: true },
    { index: 2, label: "Robin", color: "teal", kids: true },
  ] }, pin: null });
  const rows = el("choice-rows").children;
  assert.equal(rows[1].querySelector(".lock-icon").attributes["aria-hidden"], "true");
  assert.equal(rows[1].querySelector(".sr-only").textContent, "PIN required");
  assert.equal(rows[0].querySelector(".sr-only"), null);
  assert.equal(rows[1].querySelector(".kids-pill"), null);
  assert.equal(rows[2].querySelector(".kids-pill").textContent, "Kids");
  assert.equal(rows[2].querySelector(".kids-pill").attributes["data-dye"], "teal");
  assert.equal(rows[0].querySelector(".lock-icon"), null);
  assert.ok(el("modal-pin").hidden);

  const pin = {
    title: "Enter PIN for Sam", color: "bottle", need: 5, entered: 2, focused: 4, pending: false,
    error: "invalid", error_text: "That PIN didn’t match. 2 tries left.", hint: "", cooldown_s: 0, attempts_left: 2,
  };
  renderOverlays({ choice: null, pin });
  assert.ok(el("modal-choice").hidden);
  assert.equal(el("modal-pin").hidden, false);
  assert.equal(el("pin-title").textContent, "Enter PIN for Sam");
  assert.equal(el("pin-swatch").attributes["data-dye"], "bottle");
  const dots = el("pin-dots");
  assert.deepEqual(dots.children.map(d => d.className), ["pin-dot filled", "pin-dot filled", "pin-dot", "pin-dot", "pin-dot"]);
  assert.equal(dots.attributes["aria-label"], "2 of 5 digits entered");
  assert.equal(el("pin-status").className, "pin-status error");
  assert.equal(el("pin-status").textContent, "That PIN didn’t match. 2 tries left.");
  assert.equal(el("pin-announce").textContent, "That PIN didn’t match. 2 tries left.");
  const keys = el("pin-keys").children;
  assert.deepEqual(keys.map(k => k.textContent), ["1", "2", "3", "4", "5", "6", "7", "8", "9", "⌫", "0", "✓", "Cancel"]);
  assert.deepEqual(keys.map(k => +k.dataset.i), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  assert.ok(keys.every(k => +k.dataset.z === ABI.FocusZone.post_episode_actions + 1));
  assert.match(keys[4].className, /focused/);
  assert.match(keys[11].className, /dim/); // ✓ needs every digit of this profile's PIN.
  assert.doesNotMatch(keys[9].className, /dim/);
  assert.equal(keys[9].attributes["aria-label"], "Delete");
  assert.match(keys[12].className, /pin-cancel/);
  assert.equal(el("pin-hints").textContent, "OK Select · Back Delete");
  click(keys[7]);
  assert.deepEqual(pointers.pop(), [ABI.PointerKind.click, ABI.FocusZone.post_episode_actions + 1, 7]);

  renderOverlays({ choice: null, pin: { ...pin, entered: 4 } });
  assert.match(el("pin-keys").children[11].className, /dim/, "four of five digits cannot submit");
  renderOverlays({ choice: null, pin: { ...pin, entered: 5 } });
  assert.doesNotMatch(el("pin-keys").children[11].className, /dim/);
  renderOverlays({ choice: null, pin });

  renderOverlays({ choice: null, pin: { ...pin, entered: 0, focused: 12, error: "locked", error_text: "Too many tries. Try again in 1:05", cooldown_s: 65 } });
  assert.equal(el("pin-status").className, "pin-status warn");
  assert.equal(el("pin-announce").textContent, "Too many tries. Try again in 1:05");
  // The countdown ticks on screen without re-announcing the live region each second.
  renderOverlays({ choice: null, pin: { ...pin, entered: 0, focused: 12, error: "locked", error_text: "Too many tries. Try again in 1:04", cooldown_s: 64 } });
  assert.equal(el("pin-status").textContent, "Too many tries. Try again in 1:04");
  assert.equal(el("pin-announce").textContent, "Too many tries. Try again in 1:05");
  assert.ok(keys.slice(0, 12).every(k => /dim/.test(k.className) && k.dataset.i === undefined));
  assert.equal(keys[12].dataset.i, "12");
  assert.equal(el("pin-hints").textContent, "OK Select · Back Close");
  click(keys[4]);
  assert.equal(pointers.length, 0);

  renderOverlays({ choice: null, pin: { ...pin, error: null, error_text: null, entered: 5, pending: true, hint: "Checking…" } });
  assert.equal(el("pin-status").textContent, "Checking…");
  assert.ok(keys.every(k => k.dataset.i === undefined));
  renderOverlays({ choice: null, pin: null });
  assert.ok(el("modal-pin").hidden);
  assert.equal(el("pin-keys").children.length, 0);
});

test("number keys 0-9 (top row and keypad) reach the engine on first press only", () => {
  const { state, bindInput, document } = shell();
  const sent = [];
  state.core.dpad = (code, repeat) => sent.push([code, repeat]);
  document.body.getAttribute = name => document.body.attributes[name] ?? null;
  bindInput();
  const press = (keyCode, repeat = false) => {
    let prevented = false;
    document.keydownHandler({ keyCode, repeat, preventDefault() { prevented = true; } });
    return prevented;
  };
  for (let d = 0; d <= 9; d++) assert.ok(press(48 + d));
  assert.ok(press(96 + 7));
  assert.ok(press(53, true));
  assert.ok(press(96 + 7, true));
  assert.deepEqual(sent, [
    ...Array.from({ length: 10 }, (_, d) => [ABI.DpadAction["digit_" + d], false]),
    [ABI.DpadAction.digit_7, false],
  ]);
});

test("same-viewer policy_rev changes clear warm Home and response caches while preserving playback and prefs", async () => {
  const { start, server, state, brain, handleWsEvent, requests } = shell();
  let kidRev = 1;
  let kidName = "Robin";
  let kidCeiling = "pg";
  let samName = "Sam";
  const roster = () => response({
    active_id: "profile:kid",
    default_id: "profile:kid",
    active_restricted: kidCeiling !== null,
    profiles: [
      { id: "household", name: "Everyone" },
      { id: sam, name: samName, policy_rev: 0 },
      { id: "profile:kid", name: kidName, is_kids: kidCeiling !== null, max_maturity: kidCeiling, policy_rev: kidRev },
      { id: "guest", name: "Guest" },
    ],
  });
  server.route = req => {
    if (req.path === "profiles") return roster();
    if (req.path === "playback/prefs") return response({ rev: 2, audio_lang: "ja", subtitle_lang: "en" });
    if (req.path === "feed/movies_trending") return response({ items: [{ id: "movie:1", title: "Alpha" }], has_more: false });
    if (req.path === "feed/series_trending") return response({ items: [{ id: "series:42", title: "Show" }], has_more: false });
  };
  await start();
  // Warm response cache and playback/prefs state for the active viewer.
  await brain.getFeedRaw("movies_trending", 0);
  await brain.getFeedRaw("series_trending", 0);
  assert.ok(brain.getCachedHome(), "initial Home should be cached");
  assert.equal(requests("feed/movies_trending").length, 1);
  assert.equal(requests("feed/series_trending").length, 1);
  assert.equal(state.playbackPrefs.audio_lang, "ja");
  assert.equal(state.playbackPrefs.sub_lang, "en");
  let stopped = 0;
  state.player = { active: true, stop() { stopped++; } };

  // Name/avatar or unrelated profile edit keeps policy_rev unchanged: caches stay warm and Home is not reloaded.
  const homesBeforeUnrelated = requests("home").length;
  kidName = "Robyn";
  samName = "Samuel";
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  assert.equal(requests("home").length, homesBeforeUnrelated, "name/unrelated edit must not reload Home");
  await brain.getFeedRaw("movies_trending", 0);
  await brain.getFeedRaw("series_trending", 0);
  assert.equal(requests("feed/movies_trending").length, 1, "warm movie feed cache survives unrelated profile edit");
  assert.equal(requests("feed/series_trending").length, 1, "warm series feed cache survives unrelated profile edit");

  // Restricted -> restricted policy edit bumps policy_rev (1 -> 2): caches clear and Home reloads without stopping playback.
  kidCeiling = "g";
  kidRev = 2;
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  assert.equal(requests("home").length, homesBeforeUnrelated + 1, "policy_rev bump must reload Home");
  assert.equal(stopped, 0, "policy edit must preserve active playback");
  assert.equal(state.playbackPrefs.audio_lang, "ja");
  assert.equal(state.playbackPrefs.sub_lang, "en");
  await brain.getFeedRaw("movies_trending", 0);
  await brain.getFeedRaw("series_trending", 0);
  assert.equal(requests("feed/movies_trending").length, 2, "movie feed cache must be invalidated on policy_rev change");
  assert.equal(requests("feed/series_trending").length, 2, "series feed cache must be invalidated on policy_rev change");

  // Loosening (restricted -> unrestricted) bumps policy_rev (2 -> 3): clears caches and reloads Home again.
  // A delayed pre-edit feed GET must retry via savedRevision instead of repopulating stale data.
  let holdFeed = Promise.withResolvers();
  let feedDeliveries = 0;
  server.route = req => {
    if (req.path === "profiles") return roster();
    if (req.path === "playback/prefs") return response({ rev: 2, audio_lang: "ja", subtitle_lang: "en" });
    if (req.path === "feed/movies_trending") {
      feedDeliveries++;
      if (feedDeliveries === 1) return holdFeed.promise;
      return response({ items: [{ id: "movie:fresh", title: "Fresh" }], has_more: false });
    }
    if (req.path === "feed/series_trending") return response({ items: [{ id: "series:42", title: "Show" }], has_more: false });
  };
  brain.clearResponseCache();
  const inFlightFeed = brain.getFeedRaw("movies_trending", 0);
  kidCeiling = null;
  kidRev = 3;
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  holdFeed.resolve(response({ items: [{ id: "movie:stale", title: "Stale" }], has_more: false }));
  const finalFeed = JSON.parse(await inFlightFeed);
  assert.deepEqual(finalFeed.items.map(i => i.id), ["movie:fresh"], "delayed pre-edit feed GET must retry via savedRevision");
  assert.equal(requests("home").length, homesBeforeUnrelated + 2, "loosening policy_rev must reload Home");
  const cachedAfter = JSON.parse(await brain.getFeedRaw("movies_trending", 0));
  assert.deepEqual(cachedAfter.items.map(i => i.id), ["movie:fresh"], "cached feed holds only post-edit data");
  assert.equal(stopped, 0);
});

test("same-viewer policy_rev edits deliver retried series and search callbacks while viewer switches retire them", async () => {
  const { start, server, state, el, handleWsEvent, executeCommand, feeds } = shell("profile:kid");
  let kidRev = 1;
  let activeId = "profile:kid";
  const roster = () => response({
    active_id: activeId,
    default_id: "profile:kid",
    active_restricted: activeId === "profile:kid",
    profiles: [
      { id: "household", name: "Everyone", policy_rev: 0 },
      { id: "profile:kid", name: "Robin", is_kids: true, max_maturity: "pg", policy_rev: kidRev },
    ],
  });

  const holdSeries7 = Promise.withResolvers();
  const holdSeries8 = Promise.withResolvers();
  const holdSearch = Promise.withResolvers();
  const holdRecall = Promise.withResolvers();
  const holdSwitchSeries = Promise.withResolvers();
  let series7Hits = 0;
  let series8Hits = 0;
  let searchHits = 0;
  let recallHits = 0;
  let switchSeriesHits = 0;

  server.route = req => {
    if (req.path === "profiles") return roster();
    if (req.path === "profiles/select") {
      activeId = req.body.profile_id;
      return roster();
    }
    if (req.path === "series/7") {
      series7Hits++;
      if (series7Hits === 1) return holdSeries7.promise;
      return response({ item: { id: "series:7", title: "Fresh Series 7" }, episodes: [] });
    }
    if (req.path === "series/8") {
      series8Hits++;
      if (series8Hits === 1) return holdSeries8.promise;
      return failure(403, { code: "CONTENT_BLOCKED", error: "Not on Robin’s profile." });
    }
    if (req.path === "search") {
      searchHits++;
      if (searchHits === 1) return holdSearch.promise;
      return response([{ id: "movie:fresh-search", kind: "movie", title: "Fresh Search Hit" }]);
    }
    if (req.path === "recall") {
      recallHits++;
      if (recallHits === 1) return holdRecall.promise;
      return response({ works: [{ id: "movie:fresh-recall", kind: "movie", title: "Fresh Recall Hit" }], entities: [] });
    }
    if (req.path === "series/9") {
      switchSeriesHits++;
      if (switchSeriesHits === 1) return holdSwitchSeries.promise;
      return response({ item: { id: "series:9", title: "Should Not Retry" }, episodes: [] });
    }
  };

  await start();
  feeds.length = 0;

  // 1. In-flight load_series during policy_rev bump retries and reaches core.feed(FK.series).
  executeCommand({ cmd: "load_series", tmdb_id: 7 });
  await flush();
  assert.equal(series7Hits, 1);
  kidRev = 2;
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  holdSeries7.resolve(response({ item: { id: "series:7", title: "Stale Series 7" }, episodes: [] }));
  await flush();
  await flush();
  const series7Feeds = feeds.filter(f => f.kind === ABI.FeedKind.series);
  assert.equal(series7Hits, 2);
  assert.ok(series7Feeds.some(f => f.data?.item?.title === "Fresh Series 7"), "retried series must reach Zig core");
  assert.ok(series7Feeds.every(f => f.data?.item?.title !== "Stale Series 7"), "stale series must never reach Zig core");
  assert.ok(series7Feeds.every(f => !f.failed));

  // 2. In-flight load_series tightened to 403 CONTENT_BLOCKED settles feedFailed + toast immediately.
  feeds.length = 0;
  executeCommand({ cmd: "load_series", tmdb_id: 8 });
  await flush();
  assert.equal(series8Hits, 1);
  kidRev = 3;
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  holdSeries8.resolve(response({ item: { id: "series:8", title: "Stale Series 8" }, episodes: [] }));
  await flush();
  await flush();
  assert.equal(series8Hits, 2);
  assert.ok(feeds.some(f => f.kind === ABI.FeedKind.series && f.failed === true), "tightened series 403 must call feedFailed immediately");
  assert.equal(el("toast").textContent, "Not on Robin’s profile.");

  // 3. In-flight search + recall during policy_rev bump retries both and delivers fresh search results.
  feeds.length = 0;
  executeCommand({ cmd: "search", query: "dune" });
  await flush();
  assert.equal(searchHits, 1);
  assert.equal(recallHits, 1);
  kidRev = 4;
  handleWsEvent({ type: "profiles_changed" });
  await flush();
  await flush();
  holdSearch.resolve(response([{ id: "movie:stale-search", kind: "movie", title: "Stale Search Hit" }]));
  holdRecall.resolve(response({ works: [{ id: "movie:stale-recall", kind: "movie", title: "Stale Recall Hit" }], entities: [] }));
  await flush();
  await flush();
  const homeFeeds = feeds.filter(f => f.kind === ABI.FeedKind.home).map(f => JSON.stringify(f.data));
  assert.equal(searchHits, 2);
  assert.equal(recallHits, 2);
  assert.ok(homeFeeds.some(raw => raw.includes("Fresh Search Hit")), "retried search must reach Zig core");
  assert.ok(homeFeeds.every(raw => !raw.includes("Stale Search Hit") && !raw.includes("Stale Recall Hit")));

  // 4. Real viewer switch still retires in-flight series without retrying or delivering stale data.
  feeds.length = 0;
  executeCommand({ cmd: "load_series", tmdb_id: 9 });
  await flush();
  assert.equal(switchSeriesHits, 1);
  await executeCommand({ cmd: "select_profile", expected_profile_id: "profile:kid", profile_id: "household" });
  await flush();
  feeds.length = 0;
  holdSwitchSeries.resolve(response({ item: { id: "series:9", title: "Stale Pre-Switch" }, episodes: [] }));
  await flush();
  await flush();
  assert.equal(switchSeriesHits, 1, "viewer switch must not retry old viewer's series request");
  assert.equal(feeds.filter(f => f.kind === ABI.FeedKind.series).length, 0);
  assert.equal(state.brain.viewer.id, "household");
});

test("older profile-aware Brains that omit blur_unwatched_episodes do not revert the local toggle", async () => {
  const { start, server, state, feeds, storage, executeCommand } = shell(sam);
  server.route = req => {
    if (req.path === "playback/prefs") {
      // Simulate an older Brain that supports profiles & playback/prefs but ignores blur_unwatched_episodes.
      return response({ audio_lang: "original", subtitle_lang: "en", rev: req.method === "POST" ? 4 : 3 });
    }
  };
  await start();
  assert.equal(state.playbackPrefs.blur_unwatched_episodes, false);
  executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(state.playbackPrefs.blur_unwatched_episodes, true);
  assert.equal(feeds.filter(f => f.kind === ABI.FeedKind.settings).at(-1).data.blur_unwatched_episodes, true);
  const stored = JSON.parse(storage.get("velvet_tv_blur_fallback_v1"));
  assert.equal(stored[`brain-one\u0000${sam}`], true);
});

test("post-episode slate hides and clears stale backdrop art when next slate has no artwork and restores on valid art", async () => {
  const { start, el, renderPlayback } = shell(sam);
  await start();
  const backdrop = el("post-ep-backdrop");

  // First slate shows blurred next-episode still (no show backdrop).
  renderPlayback({
    blur_unwatched: true,
    post_episode: {
      has_next: true,
      still_is_next: true,
      next_watched: false,
      backdrop: "",
      still: "/still/next-spoiler.jpg",
      show_title: "Show A",
      next_season: 1,
      next_episode: 2,
      next_title: "Spoiler Ep",
      completed_season: 1,
      completed_episode: 1,
      action_idx: 0,
    },
  });
  assert.equal(backdrop.hidden, false);
  assert.match(backdrop.src, /next-spoiler\.jpg/);
  assert.equal(backdrop.classList.contains("spoiler-blur"), true);

  // Next slate has NO artwork: must clear stale src and hide backdrop rather than unblurring the old still.
  renderPlayback({
    blur_unwatched: true,
    post_episode: {
      has_next: false,
      still_is_next: false,
      next_watched: false,
      backdrop: "",
      still: "",
      show_title: "Show B",
      completed_season: 1,
      completed_episode: 10,
      action_idx: 1,
    },
  });
  assert.equal(backdrop.hidden, true);
  assert.equal(backdrop.getAttribute("src"), null);
  assert.equal(backdrop.classList.contains("spoiler-blur"), false);

  // Valid artwork on a subsequent slate restores visibility cleanly.
  renderPlayback({
    blur_unwatched: true,
    post_episode: {
      has_next: true,
      still_is_next: true,
      next_watched: true,
      backdrop: "/backdrop/show-c.jpg",
      still: "/still/watched.jpg",
      show_title: "Show C",
      next_season: 2,
      next_episode: 1,
      next_title: "Return",
      completed_season: 1,
      completed_episode: 8,
      action_idx: 0,
    },
  });
  assert.equal(backdrop.hidden, false);
  assert.match(backdrop.src, /watched\.jpg/);
  assert.equal(backdrop.classList.contains("spoiler-blur"), false);
});

test("reset_settings clears only the active viewer's older-Brain blur fallback so reconnect keeps defaults while preserving other profiles", async () => {
  const { start, server, state, storage, executeCommand } = shell(sam);
  server.route = req => {
    if (req.path === "playback/prefs") {
      return response({ audio_lang: "original", subtitle_lang: "en", rev: req.method === "POST" ? 4 : 3 });
    }
  };
  // Pre-seed another profile's fallback entry alongside Sam's (namespaced by Brain identity).
  const samKey = `brain-one\u0000${sam}`;
  const hhKey = "brain-one\u0000household";
  storage.set("velvet_tv_blur_fallback_v1", JSON.stringify({ [samKey]: true, [hhKey]: true }));
  await start();
  assert.equal(state.playbackPrefs.blur_unwatched_episodes, true);

  executeCommand({ cmd: "reset_settings" });
  await flush();
  assert.equal(state.playbackPrefs.blur_unwatched_episodes, false);
  const storedAfterReset = JSON.parse(storage.get("velvet_tv_blur_fallback_v1"));
  assert.equal(Object.prototype.hasOwnProperty.call(storedAfterReset, samKey), false);
  assert.equal(storedAfterReset[hhKey], true);
});

test("older-Brain blur fallback handles early toggle before GET, failed GET, explicit server override, Guest late GET, ephemeral viewer, and Brain switch", async () => {
  const samKey = `brain-one\u0000${sam}`;
  // 1. Toggle before first GET finishes (older rev-only Brain): stays true and persists fallback.
  const pendingGet = Promise.withResolvers();
  const s1 = shell(sam);
  s1.server.route = req => {
    if (req.path === "playback/prefs" && req.method === "GET") return pendingGet.promise;
    if (req.path === "playback/prefs" && req.method === "POST") {
      return response({ audio_lang: "original", subtitle_lang: "en", rev: 2 });
    }
  };
  await s1.start();
  s1.executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(s1.state.playbackPrefs.blur_unwatched_episodes, true);
  assert.equal(JSON.parse(s1.storage.get("velvet_tv_blur_fallback_v1"))[samKey], true);
  // Late GET reply from older Brain (rev 1 < 2) cannot revert it.
  pendingGet.resolve(response({ audio_lang: "original", subtitle_lang: "en", rev: 1 }));
  await flush();
  assert.equal(s1.state.playbackPrefs.blur_unwatched_episodes, true);

  // 2. Toggle after failed GET (503) followed by older rev-only POST reply: sticks and persists fallback.
  const s2 = shell(sam);
  s2.server.route = req => {
    if (req.path === "playback/prefs" && req.method === "GET") return response({}, 503);
    if (req.path === "playback/prefs" && req.method === "POST") {
      return response({ audio_lang: "original", subtitle_lang: "en", rev: 3 });
    }
  };
  await s2.start();
  s2.executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(s2.state.playbackPrefs.blur_unwatched_episodes, true);
  assert.equal(JSON.parse(s2.storage.get("velvet_tv_blur_fallback_v1"))[samKey], true);

  // 3. Explicit server value overrides any stale local fallback and clears it.
  const s3 = shell(sam);
  s3.storage.set("velvet_tv_blur_fallback_v1", JSON.stringify({ [samKey]: true }));
  s3.server.route = req => {
    if (req.path === "playback/prefs") {
      return response({ audio_lang: "original", subtitle_lang: "en", blur_unwatched_episodes: false, rev: 5 });
    }
  };
  await s3.start();
  assert.equal(s3.state.playbackPrefs.blur_unwatched_episodes, false);
  assert.equal(s3.storage.get("velvet_tv_blur_fallback_v1"), undefined);

  // 4. Guest toggle before a late prefs update stays true in-memory only, never POSTs or persists, and clears on leave.
  const s4 = shell("guest");
  s4.server.route = req => {
    if (req.path === "playback/prefs") {
      return response({ audio_lang: "original", subtitle_lang: "en", blur_unwatched_episodes: false, rev: 2 });
    }
  };
  await s4.start();
  s4.executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(s4.state.playbackPrefs.blur_unwatched_episodes, true);
  // A late broadcast/GET saying blur_unwatched_episodes=false cannot overwrite Guest's in-memory toggle.
  s4.handleWsEvent({ type: "playback_prefs", viewer_id: "guest", rev: 3, blur_unwatched_episodes: false });
  assert.equal(s4.state.playbackPrefs.blur_unwatched_episodes, true);
  assert.equal(s4.requests("playback/prefs").filter(r => r.method === "POST").length, 0);
  assert.equal(s4.storage.get("velvet_tv_blur_fallback_v1"), undefined);
  await s4.executeCommand(select("household", "guest"));
  await flush();
  assert.equal(s4.state.playbackPrefs.blur_unwatched_episodes, false);

  // 5. Temporary viewer:* is ephemeral: never persists fallback or POSTs.
  const s5 = shell("viewer:pat");
  s5.server.route = req => {
    if (req.path === "profiles") {
      return response({
        active_id: "viewer:pat",
        default_id: "household",
        profiles: [...profiles, { id: "viewer:pat", name: "Pat", avatar: "lamp", color: "blue", source_matching: {} }],
      });
    }
    if (req.path === "playback/prefs") {
      return response({ audio_lang: "original", subtitle_lang: "en", rev: 1 });
    }
  };
  await s5.start();
  s5.executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(s5.state.playbackPrefs.blur_unwatched_episodes, true);
  assert.equal(s5.requests("playback/prefs").filter(r => r.method === "POST").length, 0);
  assert.equal(s5.storage.get("velvet_tv_blur_fallback_v1"), undefined);

  // 6. Two older Brains both using "household" keep separate fallback entries.
  const s6 = shell("household");
  s6.server.route = req => {
    if (req.path === "playback/prefs") {
      return response({ audio_lang: "original", subtitle_lang: "en", rev: req.method === "POST" ? 2 : 1 });
    }
  };
  await s6.start();
  s6.executeCommand({ cmd: "set_playback_settings", blur_unwatched_episodes: true });
  await flush();
  assert.equal(JSON.parse(s6.storage.get("velvet_tv_blur_fallback_v1"))["brain-one\u0000household"], true);
  s6.server.id = "brain-two";
  await s6.connectBrain(address);
  await flush();
  assert.equal(s6.state.playbackPrefs.blur_unwatched_episodes, false);
});

test("renderWall shows watched badge and offsets origin dot beside it without overlap", async () => {
  const { start, el, renderWall } = shell(sam);
  await start();
  renderWall({
    has_data: true,
    origin_id: "movie:1",
    items: [
      { id: "movie:1", title: "Watched Origin", poster: "/p1.jpg", poster_has_title: true, watched: true },
      { id: "movie:2", title: "Watched Other", poster: "/p2.jpg", poster_has_title: true, watched: true },
      { id: "movie:3", title: "Unwatched", poster: "/p3.jpg", poster_has_title: true, watched: false },
    ],
  });
  const cards = el("wall-items").children;
  assert.equal(cards.length, 3);
  assert.ok(cards[0].querySelector(".card-watched"), "origin card renders watched badge");
  const originDot = cards[0].querySelector(".wall-origin-dot");
  assert.ok(originDot, "origin card renders origin dot");
  assert.equal(originDot.classList.contains("beside-watched"), true, "origin dot shifts beside watched badge");
  assert.ok(cards[1].querySelector(".card-watched"), "non-origin watched card renders watched badge");
  assert.equal(cards[2].querySelector(".card-watched"), null, "unwatched card omits watched badge");
});

test("applyPosterSize keeps previous valid focus index when refreshing the artwork window", async () => {
  const { start, state, applyPosterSize } = shell(sam);
  await start();
  // Populate 48 portrait grid cards and focus index 40 (row 5 in compact 8-col, far from row 0).
  state.gridLandscape = false;
  state.gridArt = Array.from({ length: 48 }, (_, i) => ({
    img: element(),
    url: `http://brain.local/art/${i}.jpg`,
    state: 0,
  }));
  state.focusIdx = 40;
  applyPosterSize("compact");
  // Index 40's neighborhood loads immediately; row 0 (index 0) must NOT be eagerly fetched.
  assert.equal(state.gridArt[40].state, 2);
  assert.equal(state.gridArt[40].img.src, "http://brain.local/art/40.jpg");
  assert.notEqual(state.gridArt[0].state, 2);
  assert.equal(state.gridArt[0].img.src, undefined);
});

test("watched_changed during active playback updates playbackQueueCtx Up Next and loaded episode rows without reloading Home or restarting", async () => {
  const { start, state, player, feeds, requests, el, handleWsEvent, renderPlayback } = shell(sam);
  await start();
  await player.start({ mediaId: "series:42", season: 1, episode: 1, playbackId: "pb-1", url: "https://video.test/1" });
  state.playbackQueueCtx = {
    active: true,
    series_id: "series:42",
    current_season: 1,
    current_episode: 1,
    loaded_season: 1,
    seasons: [{ season_number: 1, name: "Season 1", episode_count: 3 }],
    episodes: [
      { season: 1, episode: 1, title: "Pilot", still_path: "/still/1.jpg", progress: { watched: true, percent: 100 } },
      { season: 1, episode: 2, title: "Twist", still_path: "/still/2.jpg", progress: null },
    ],
    next_episode: { season: 1, episode: 2, title: "Twist", still_path: "/still/2.jpg", watched: false },
  };
  const homeCountBefore = requests("home").length;
  const queueFeedsBefore = feeds.filter(f => f.kind === ABI.FeedKind.playback_queue).length;

  // Different viewer, different show, same-numeric-ID movie, or title scope must be ignored.
  handleWsEvent({ type: "watched_changed", viewer_id: "household", media_id: "series:42", scope: "episode", season: 1, episode: 2, watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:999", scope: "episode", season: 1, episode: 2, watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "movie:42", kind: "movie", scope: "title", watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "movie:42", scope: "episode", season: 1, episode: 2, watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:42", scope: "title", watched: true });
  assert.equal(state.playbackQueueCtx.next_episode.watched, false);
  assert.equal(feeds.filter(f => f.kind === ABI.FeedKind.playback_queue).length, queueFeedsBefore);

  // Season scope marks aired episodes only, leaving future unaired episodes unwatched/blurred (including Up Next).
  state.playbackQueueCtx.episodes.push({ season: 1, episode: 3, title: "Future", still_path: "/still/3.jpg", air_date: "2099-01-01", progress: null });
  state.playbackQueueCtx.next_episode.air_date = "2099-01-01";
  state.playbackQueueCtx.episodes[1].air_date = "2099-01-01";
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:42", scope: "season", season: 1, watched: true });
  assert.equal(state.playbackQueueCtx.next_episode.watched, false);
  assert.equal(state.playbackQueueCtx.episodes[1].progress, null);
  assert.equal(state.playbackQueueCtx.episodes[2].progress, null);
  // Restore aired date for subsequent episode mark/unmark assertions.
  state.playbackQueueCtx.next_episode.air_date = "2020-01-08";
  state.playbackQueueCtx.episodes[1].air_date = "2020-01-08";

  // Matching viewer + title + next episode MARK: updates both next_episode and loaded episode row, feeds queue once, no Home reload.
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "tv:42", scope: "episode", season: 1, episode: 2, watched: true });
  assert.equal(state.playbackQueueCtx.next_episode.watched, true);
  assert.equal(state.playbackQueueCtx.episodes[1].progress.watched, true);
  assert.equal(feeds.filter(f => f.kind === ABI.FeedKind.playback_queue).length, queueFeedsBefore + 1);
  assert.equal(requests("home").length, homeCountBefore);
  assert.equal(player.active, true);

  // Matching UNMARK: re-blurs both Up Next and already-loaded tray row.
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:42", scope: "episode", season: 1, episode: 2, watched: false });
  assert.equal(state.playbackQueueCtx.next_episode.watched, false);
  assert.equal(state.playbackQueueCtx.episodes[1].progress, null);
  assert.equal(feeds.filter(f => f.kind === ABI.FeedKind.playback_queue).length, queueFeedsBefore + 2);
  assert.equal(requests("home").length, homeCountBefore);

  // Up Next still clears stale src when hidden so no stale frame flashes later.
  renderPlayback({ blur_unwatched: true, up_next: { season: 1, episode: 2, title: "Twist", still: "/still/2.jpg", watched: false } });
  assert.match(el("up-next-still").src, /still%2F2\.jpg/);
  assert.equal(el("up-next-still").classList.contains("spoiler-blur"), true);
  renderPlayback({ blur_unwatched: true, up_next: { season: 1, episode: 2, title: "Twist", still: "", watched: false } });
  assert.equal(el("up-next-still").hidden, true);
  assert.equal(el("up-next-still").getAttribute("src"), null);
  assert.equal(el("up-next-still").src, undefined);

  // Anime franchise spine: matched single-film part (`entity_kind === "movie"`) marks/unmarks ONLY unit 1 of its
  // season (Up Next + loaded row), while unmatched films, non-film title scopes, and other cours stay untouched.
  state.playbackQueueCtx = {
    active: true,
    series_id: "work:71",
    current_season: 1,
    current_episode: 2,
    loaded_season: 2,
    seasons: [
      { season_number: 1, name: "Cour 1", work_id: 71, media_id: "work:71", entity_kind: "cour", episode_count: 2 },
      { season_number: 2, name: "The Film", work_id: 73, media_id: "al:730", entity_kind: "movie", episode_count: 1 },
      { season_number: 3, name: "Cour 2", work_id: 72, media_id: "work:72", entity_kind: "cour", episode_count: 2 },
    ],
    episodes: [
      { season: 2, episode: 1, title: "The Film", air_date: "2024-06-01", progress: null },
    ],
    next_episode: { season: 2, episode: 1, title: "The Film", air_date: "2024-06-01", watched: false },
  };
  // Negative: unmatched film and non-film cour title scope are ignored.
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "al:999", work_id: 999, kind: "movie", scope: "title", watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "work:72", work_id: 72, kind: "anime", scope: "title", watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "work:72", work_id: 72, kind: "anime", scope: "season", season: 1, watched: true });
  assert.equal(state.playbackQueueCtx.next_episode.watched, false);
  assert.equal(state.playbackQueueCtx.episodes[0].progress, null);
  // Positive: matched film part marks and unmarks ONLY Season 2 unit 1.
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "al:730", work_id: 73, kind: "movie", scope: "title", watched: true });
  assert.equal(state.playbackQueueCtx.next_episode.watched, true);
  assert.equal(state.playbackQueueCtx.episodes[0].progress.watched, true);
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "al:730", work_id: 73, kind: "movie", scope: "title", watched: false });
  assert.equal(state.playbackQueueCtx.next_episode.watched, false);
  assert.equal(state.playbackQueueCtx.episodes[0].progress, null);

  // Post-episode action buttons must NOT show .focused behind an active Episode Tray.
  const origU32 = state.core.u32;
  state.core.u32 = key => key === "focus_zone" ? ABI.FocusZone.playback_tray_episodes : origU32.call(state.core, key);
  renderPlayback({
    post_episode: { has_next: true, show_title: "Show", next_season: 1, next_episode: 2, next_title: "Ep 2", completed_season: 1, completed_episode: 1, action_idx: 0 },
  });
  assert.equal(el("post-ep-actions").children.some(b => b.classList.contains("focused")), false);
  state.core.u32 = key => key === "focus_zone" ? ABI.FocusZone.post_episode_actions : origU32.call(state.core, key);
  renderPlayback({
    post_episode: { has_next: true, show_title: "Show", next_season: 1, next_episode: 2, next_title: "Ep 2", completed_season: 1, completed_episode: 1, action_idx: 0 },
  });
  assert.equal(el("post-ep-actions").children[0].classList.contains("focused"), true);
  assert.equal(el("post-ep-actions").children[1].classList.contains("focused"), false);
  state.core.u32 = origU32;
});

test("renderSeries and playback tray reuse episode row and image nodes across focus steps and unblur live in-place", async () => {
  const { start, el, renderSeries, renderPlayback } = shell(sam);
  await start();

  // 1. Series episodes: focus movement across 3 episodes retains exact row & <img> identity;
  // marking E2 watched unblurs E2's exact <img> in-place without dropping .focused.
  const baseSeries = {
    item: { id: "series:42", title: "Show", year: 2024 },
    seasons: [{ number: 1, name: "Season 1", episode_count: 3, watched_count: 1 }],
    season_idx: 0,
    active_season_idx: 0,
    episode_idx: 0,
    blur_unwatched: true,
    guest: false,
    episodes: [
      { episode: 1, title: "Pilot", still: "/s1e1.jpg", runtime_mins: 45, rating: 8.5, overview: "One.", watched: true, percent: 100 },
      { episode: 2, title: "Twist", still: "/s1e2.jpg", runtime_mins: 48, rating: 9.1, overview: "Two.", watched: false, percent: 0 },
      { episode: 3, title: "Finale", still: "/s1e3.jpg", runtime_mins: 52, rating: 9.4, overview: "Three.", watched: false, percent: 0 },
    ],
  };
  renderSeries(baseSeries);
  const rows = el("series-episodes").children;
  const row1 = rows[1];
  const img1 = row1.children[0].children[0];
  row1.classList.add("focused");
  assert.equal(img1.classList.contains("spoiler-blur"), true);

  // Moving focus index re-renders with identical episode data: exact row & img nodes reused.
  renderSeries({ ...baseSeries, episode_idx: 1 });
  renderSeries({ ...baseSeries, episode_idx: 2 });
  assert.equal(el("series-episodes").children[1], row1);
  assert.equal(el("series-episodes").children[1].children[0].children[0], img1);
  assert.equal(row1.classList.contains("focused"), true);

  // Marking E2 watched clears spoiler-blur on the exact same <img> and preserves .focused on the row.
  const markedEps = baseSeries.episodes.map((ep, i) => i === 1 ? { ...ep, watched: true, percent: 100 } : ep);
  renderSeries({ ...baseSeries, episode_idx: 1, episodes: markedEps });
  assert.equal(el("series-episodes").children[1], row1);
  assert.equal(el("series-episodes").children[1].children[0].children[0], img1);
  assert.equal(img1.classList.contains("spoiler-blur"), false);
  assert.equal(row1.classList.contains("focused"), true);
  assert.equal(row1.querySelector(".ep-mark-chip").textContent, "Watched");

  // Changing still URL across season/title replaces the <img> node (preventing stale pixel flash)
  // and keeps <img> placed before .ep-progress-bar inside .ep-still-wrap.
  const season2Eps = baseSeries.episodes.map((ep, i) =>
    i === 1 ? { ...ep, still: "/s2e2.jpg", watched: false, percent: 45 } : ep
  );
  renderSeries({ ...baseSeries, episode_idx: 1, episodes: season2Eps });
  assert.equal(el("series-episodes").children[1], row1);
  const img1New = row1.children[0].children[0];
  assert.notEqual(img1New, img1, "changed still URL must replace <img> node");
  assert.equal(img1New.classList.contains("ep-still"), true);
  assert.equal(img1New.classList.contains("spoiler-blur"), true);
  assert.equal(row1.children[0].children[1].classList.contains("ep-progress-bar"), true);

  // Specials placed between regular episodes are told apart from them: SP3, E1, E2 rather than 3, 1, 2.
  const special = { ...baseSeries.episodes[0], season: 0, episode: 3, title: "" };
  renderSeries({ ...baseSeries, episodes: [special, ...baseSeries.episodes] });
  const epInfos = el("series-episodes").children.map((row) => row.children[1]);
  assert.deepEqual(epInfos.slice(0, 3).map((info) => info.children[0].textContent.split(" · ")[0]), ["SP3", "E1", "E2"]);
  assert.equal(epInfos[0].children[1].textContent, "Special 3");
  renderSeries({ ...baseSeries, episode_idx: 1, episodes: season2Eps });

  // Guest mode hides mark chip in-place without recreating row or <img>; empty list trims cleanly.
  renderSeries({ ...baseSeries, guest: true, episodes: markedEps });
  assert.equal(el("series-episodes").children[1], row1);
  assert.equal(row1.querySelector(".ep-mark-chip"), null);
  renderSeries({ ...baseSeries, episodes: [] });
  assert.equal(el("series-episodes").children.length, 0);

  // 2. Playback Episode Tray: focus movement across tray cards retains exact card & <img> identity;
  // watched change unblurs live in-place, URL change replaces <img>, and renderPlayback(null) releases tray nodes.
  const baseTray = {
    blur_unwatched: true,
    tray: {
      loaded_season: 1,
      season_idx: 0,
      episode_idx: 0,
      seasons: [{ number: 1, name: "Season 1" }],
      episodes: [
        { episode: 1, title: "Pilot", still: "/s1e1.jpg", watched: true },
        { episode: 2, title: "Twist", still: "/s1e2.jpg", watched: false },
      ],
    },
  };
  renderPlayback(baseTray);
  const trayCard1 = el("tray-episodes").children[1];
  const trayImg1 = trayCard1.children[0].children[0];
  trayCard1.classList.add("focused");
  assert.equal(trayImg1.classList.contains("spoiler-blur"), true);

  renderPlayback({ ...baseTray, tray: { ...baseTray.tray, episode_idx: 1 } });
  assert.equal(el("tray-episodes").children[1], trayCard1);
  assert.equal(el("tray-episodes").children[1].children[0].children[0], trayImg1);
  assert.equal(trayCard1.classList.contains("focused"), true);

  // A different season can reuse the same numbered row, title and still.
  const inline = { ...baseTray.tray.episodes[1], season: 0, current: true };
  renderPlayback({ ...baseTray, tray: { ...baseTray.tray, episodes: [baseTray.tray.episodes[0], inline] } });
  assert.equal(trayCard1.querySelector(".tray-ep-meta").textContent, "SP2 · Now playing · Twist");
  renderPlayback(baseTray);
  assert.equal(trayCard1.querySelector(".tray-ep-meta").textContent, "E2 · Twist");

  // Live unblur in tray keeps card, <img>, and .focused intact.
  renderPlayback({
    ...baseTray,
    tray: {
      ...baseTray.tray,
      episode_idx: 1,
      episodes: [
        { episode: 1, title: "Pilot", still: "/s1e1.jpg", watched: true },
        { episode: 2, title: "Twist", still: "/s1e2.jpg", watched: true },
      ],
    },
  });
  assert.equal(el("tray-episodes").children[1], trayCard1);
  assert.equal(el("tray-episodes").children[1].children[0].children[0], trayImg1);
  assert.equal(trayImg1.classList.contains("spoiler-blur"), false);
  assert.equal(trayCard1.classList.contains("focused"), true);

  // Switching to a different season's still URL replaces only the <img> node.
  renderPlayback({
    ...baseTray,
    tray: {
      ...baseTray.tray,
      loaded_season: 2,
      episode_idx: 1,
      episodes: [
        { episode: 1, title: "S2E1", still: "/s2e1.jpg", watched: true },
        { episode: 2, title: "S2E2", still: "/s2e2.jpg", watched: true },
      ],
    },
  });
  assert.equal(el("tray-episodes").children[1], trayCard1);
  assert.notEqual(trayCard1.children[0].children[0], trayImg1, "changed tray still URL must replace <img> node");

  // renderPlayback(null) hides playback layer and releases retained tray DOM nodes.
  renderPlayback(null);
  assert.equal(el("playback-layer").hidden, true);
  assert.equal(el("tray-episodes").children.length, 0);

  // Reopening tray rebuilds cleanly, and closing tray (tray: null) clears again.
  renderPlayback(baseTray);
  assert.equal(el("episode-tray").hidden, false);
  assert.equal(el("tray-episodes").children.length, 2);
  renderPlayback({ blur_unwatched: true, tray: null });
  assert.equal(el("episode-tray").hidden, true);
  assert.equal(el("tray-episodes").children.length, 0);

  // Stylesheet z-index order: .episode-tray sits above .post-episode-slate (46) and below .house-lights (48).
  const css = read("../../web-shell/styles.css");
  const zOf = sel => Number(css.match(new RegExp(`\\${sel}\\s*\\{[^}]*z-index:\\s*(\\d+)`))?.[1]);
  assert.ok(zOf(".episode-tray") > zOf(".post-episode-slate"), "episode-tray must stack above post-episode-slate");
  assert.ok(zOf(".episode-tray") < zOf(".house-lights"), "episode-tray must stack below house-lights");
});

test("grid poster load error resets state and schedules retry instead of locking permanently", async () => {
  const { start, state, applyPosterSize } = shell(sam);
  await start();
  state.gridLandscape = false;
  state.gridArt = [{ img: element(), url: "http://brain.local/api/v1/artwork/poster/cold.webp", state: 0 }];
  state.focusIdx = 0;
  applyPosterSize("default");

  const rec = state.gridArt[0];
  assert.equal(rec.state, 2);
  assert.equal(typeof rec.img.onerror, "function");

  // Trigger transient error: state must reset to 0 and schedule a retry timer.
  rec.img.onerror();
  assert.equal(rec.state, 0);
  assert.equal(rec.retries, 1);
  assert.ok(rec.retryTimer, "failed poster must schedule a backoff retry timer");
  clearTimeout(rec.retryTimer);
  rec.retryTimer = 0;
});

test("syncRadar forwards episode, state, confidence, found, and total badge fields to Zig core", async () => {
  const { start, server, actions } = shell();
  server.route = req => req.path === "radar" && response({
    items: [{
      media_id: "series:9",
      mode: "copy",
      summary: "2 of 6",
      season: 2,
      episode: 4,
      state: "found",
      confidence: "likely",
      found: 2,
      total: 6,
      newly_ready: false,
      revision: "rev-9",
      evidence: "hidden",
    }],
  });
  await start();
  const radarReply = actions().find(a => a.action === "radar" && a.ok);
  assert.ok(radarReply);
  assert.deepEqual(radarReply.items[0], {
    media_id: "series:9",
    mode: "copy",
    summary: "2 of 6",
    newly_ready: false,
    season: 2,
    episode: 4,
    state: "found",
    confidence: "likely",
    found: 2,
    total: 6,
    revision: "rev-9",
  });
});

test("Radar keeps found milestones and bounded household copy on reads and writes", async () => {
  const { start, server, actions, executeCommand } = shell(sam);
  const item = { media_id: "movie:7", mode: "copy", newly_ready: false, newly_found: true, arrived: true };
  const coverage = { tier: "detect", summary: "Release reminders only · Your sources check on play" };
  server.route = req => req.path === "radar" && response(req.method === "POST"
    ? { items: [], outcome: "already_available", coverage: { tier: "detect", summary: "é".repeat(81) } }
    : { items: [item], coverage: { ...coverage, private: true } });
  await start();
  assert.deepEqual(actions().at(-1), { action: "radar", ok: true, items: [item], coverage });
  await executeCommand({ cmd: "set_radar", media_id: "movie:8", mode: "copy" });
  assert.deepEqual(actions().at(-1), {
    action: "radar", ok: true, media_id: "movie:8", mode: "copy", items: [], outcome: "already_available",
  });
});

// ---------------- Custom addon catalogs ----------------

const shelf = id => ({ id, label: id, group: "list", section: "movies" });

const warmingShell = async () => {
  const tv = shell();
  tv.document.hidden = false;
  tv.catalog = { categories: [shelf("trending_movies")], addon_catalogs_warming: true };
  tv.server.route = req => req.path === "discovery" && response(tv.catalog);
  tv.reads = () => tv.requests("discovery").length;
  tv.fed = () => tv.feeds.filter(f => f.kind === ABI.FeedKind.discovery).map(f => f.data.categories.map(c => c.id));
  tv.waiting = () => [...tv.timers.values()].filter(t => t.ms === 2500).length;
  // Fires the discovery retry, if one is waiting.
  tv.passRetry = async () => {
    for (const [id, timer] of [...tv.timers]) {
      if (timer.ms !== 2500) continue;
      tv.timers.delete(id);
      timer.fn();
    }
    for (let i = 0; i < 5; i++) await flush();
  };
  await tv.start();
  return tv;
};

test("shelves of an addon the Brain is still reading arrive without a reconnect", async () => {
  const tv = await warmingShell();
  assert.equal(tv.reads(), 1);
  assert.deepEqual(tv.fed(), [["trending_movies"]]);
  await tv.passRetry();
  assert.equal(tv.reads(), 2);
  assert.equal(tv.fed().length, 1, "the same catalog is not applied again");
  tv.catalog = { categories: [shelf("trending_movies"), shelf("addoncat:lists:movie:top")] };
  await tv.passRetry();
  assert.deepEqual(tv.fed().at(-1), ["trending_movies", "addoncat:lists:movie:top"]);
  assert.equal(tv.fed().length, 2);
  assert.equal(tv.waiting(), 0, "warm: nothing left to wait for");
});

test("discovery retries are bounded, survive one failure, and end with the viewer, the connection or the app", async () => {
  const tv = await warmingShell();
  tv.server.route = req => /discovery$/.test(req.path) && response({ error: "down" }, 503);
  await tv.passRetry();
  tv.server.route = req => req.path === "discovery" && response(tv.catalog);
  for (let i = 0; i < 5; i++) await tv.passRetry();
  assert.equal(tv.reads(), 4, "three retries for one load");

  for (const end of [
    async () => { tv.executeCommand(select(sam)); await flush(); await flush(); },
    async () => { tv.brain.connected = false; await tv.passRetry(); tv.brain.connected = true; },
    async () => { tv.document.hidden = true; tv.document.visibilitychangeHandler(); tv.document.hidden = false; },
  ]) {
    tv.executeCommand({ cmd: "load_discovery" });
    for (let i = 0; i < 5; i++) await flush();
    assert.equal(tv.waiting(), 1);
    tv.server.route = req => req.path === "discovery" && response({ categories: [] });
    const before = tv.reads();
    if (!tv.document.visibilitychangeHandler) tv.bindInput();
    await end();
    for (let i = 0; i < 5; i++) await flush();
    assert.equal(tv.waiting(), 0);
    // Only a new viewer's own first load may still read discovery.
    assert.ok(tv.reads() - before <= 1);
    tv.server.route = req => req.path === "discovery" && response(tv.catalog);
  }
  assert.equal(tv.brain.viewer.id, sam);
});

test("a failed base discovery keeps the shelves, whatever the anime catalog says, and is asked again", async () => {
  const tv = await warmingShell();
  const shelves = ["trending_movies", "addoncat:lists:movie:top"];
  tv.catalog = { categories: shelves.map(shelf) };
  await tv.passRetry();
  assert.deepEqual(tv.fed().at(-1), shelves);
  const fed = tv.fed().length;

  const partial = req => {
    if (req.path === "discovery") return response({ error: "down" }, 503);
    if (req.path === "anime/discovery") return response({ categories: [] });
  };
  tv.server.route = partial;
  tv.executeCommand({ cmd: "load_discovery" });
  for (let i = 0; i < 5; i++) await flush();
  assert.equal(tv.fed().length, fed, "nothing replaced the shelves");
  assert.equal(tv.waiting(), 1);
  await tv.passRetry();
  assert.equal(tv.fed().length, fed);

  tv.catalog = { categories: [shelf("popular_movies")] };
  tv.server.route = req => req.path === "discovery" ? response(tv.catalog) : partial(req);
  await tv.passRetry();
  assert.deepEqual(tv.fed().at(-1), ["popular_movies"]);
  assert.equal(tv.waiting(), 0);
});

test("a base discovery that cannot be read keeps the shelves and is asked again", async () => {
  const whole = JSON.stringify({ categories: [shelf("trending_movies"), shelf("popular_movies")] });
  const entries = [
    [null], ["trending_movies"], [{}], [shelf("trending_movies"), null],
    ...["id", "section", "label"].flatMap(key => [undefined, "", 7].map(bad => [{ ...shelf("trending_movies"), [key]: bad }])),
  ].map(categories => JSON.stringify({ categories }));
  assert.equal(entries[0], '{"categories":[null]}');
  for (const text of [whole.slice(0, -20), "<html>", "", "null", "[]", "{}", '{"categories":{}}', ...entries]) {
    const tv = await warmingShell();
    const shelves = ["trending_movies", "addoncat:lists:movie:top"];
    tv.catalog = { categories: shelves.map(shelf) };
    await tv.passRetry();
    const fed = tv.fed().length;
    const unreadable = req => {
      if (req.path === "discovery") return { ok: true, status: 200, text: async () => text };
      if (req.path === "anime/discovery") return response({ categories: [shelf("popular_anime")] });
    };
    tv.server.route = unreadable;
    const before = tv.reads();
    tv.executeCommand({ cmd: "load_discovery" });
    for (let i = 0; i < 5; i++) await flush();
    for (let i = 0; i < 5; i++) await tv.passRetry();
    assert.equal(tv.reads() - before, 4, "asked again three times: " + text);
    assert.equal(tv.fed().length, fed, "nothing replaced the shelves: " + text);
    assert.deepEqual(tv.fed().at(-1), shelves);

    // The next one that can be read is shown.
    tv.executeCommand({ cmd: "load_discovery" });
    for (let i = 0; i < 5; i++) await flush();
    assert.equal(tv.waiting(), 1);
    tv.server.route = req => req.path === "discovery" && { ok: true, status: 200, text: async () => whole };
    await tv.passRetry();
    assert.deepEqual(tv.fed().at(-1), ["trending_movies", "popular_movies"]);
    assert.equal(tv.waiting(), 0);
  }
});

test("an IMDb-only show loads by that id, its seasons and its episode tray too", async () => {
  const tv = shell();
  await tv.start();
  const detail = (id, tmdb, imdb) => ({
    item: { id, kind: "series", ids: { tmdb, imdb }, title: "Show" }, active_season: 1,
    seasons: [{ season_number: 1 }, { season_number: 2 }], episodes: [{ season: 1, episode: 1 }],
  });
  tv.server.route = req => {
    if (req.path === "series/tt0944947") return response(detail("series:1399", 1399, "tt0944947"));
    if (req.path === "series/tt0000001/season/2") return response({ season: 2, episodes: [] });
    if (req.path === "series/tt0000002") return response({ code: "NO_EPISODE_LIST", error: "no episode list" }, 404);
    if (req.path.startsWith("works/by-media/")) return response({ error: "none" }, 404);
  };
  const shown = () => tv.feeds.filter(f => f.kind === ABI.FeedKind.series);
  const settle = async () => { for (let i = 0; i < 5; i++) await flush(); };
  tv.executeCommand({ cmd: "load_series", imdb_id: "tt0944947", media_id: "series:tt0944947" });
  await settle();
  assert.equal(shown().at(-1).data.item.id, "series:1399");
  tv.executeCommand({ cmd: "load_season", imdb_id: "tt0000001", season: 2 });
  await settle();
  assert.equal(shown().at(-1).data.season, 2);
  // Anime without a franchise spine falls back to the show.
  tv.executeCommand({ cmd: "load_work", media_id: "anime:tt0944947", imdb_id: "tt0944947" });
  await settle();
  assert.equal(shown().at(-1).data.item.id, "series:1399");
  // No list anywhere: a retryable screen, and what would help.
  tv.executeCommand({ cmd: "load_series", imdb_id: "tt0000002", media_id: "series:tt0000002" });
  await settle();
  assert.equal(shown().at(-1).failed, true);
  assert.match(tv.el("toast").textContent, /TMDb key/);
});

test("a local-only show loads its details, seasons and episode tray by its own id", async () => {
  const tv = shell();
  await tv.start();
  const id = "lshow_0123456789abcdef";
  const asked = [];
  tv.server.route = req => {
    asked.push(req.path);
    if (req.path === `series/${id}`) return response({
      item: { id: `series:${id}`, kind: "series", ids: {}, title: "Looney Tunes" }, active_season: 1930,
      seasons: [{ season_number: 1930, name: "1930" }, { season_number: 1932, name: "1932" }],
      episodes: [{ season: 1930, episode: 1 }],
    });
    if (req.path === `series/${id}/season/1932`) return response({ season: 1932, episodes: [{ season: 1932, episode: 1 }] });
  };
  const shown = () => tv.feeds.filter(f => f.kind === ABI.FeedKind.series);
  const settle = async () => { for (let i = 0; i < 5; i++) await flush(); };
  tv.executeCommand({ cmd: "load_series", show_id: id, media_id: `series:${id}` });
  await settle();
  assert.equal(shown().at(-1).data.item.id, `series:${id}`);
  tv.executeCommand({ cmd: "load_season", show_id: id, season: 1932 });
  await settle();
  assert.equal(shown().at(-1).data.season, 1932);
  assert.equal(asked.some(path => path.startsWith("works/")), false);
});

test("Library filters and facets travel as query parameters with the viewer's headers", async () => {
  const { start, server, calls, requests, feeds, executeCommand } = shell(sam);
  await start();
  server.route = req => req.path === "library/facets" && response({ section: "tv", genres: ["Noir"] });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, append: false });
  executeCommand({ cmd: "load_feed", feed: "library:tv:az", page: 2, append: true,
    watch: "in_progress", genre: "Sci-Fi & Fantasy", tag: "50% näher", source: "adapter:jf/1" });
  await flush();
  executeCommand({ cmd: "load_feed", feed: "trending_tv", page: 1, append: false, genre: "Noir" });
  executeCommand({ cmd: "fetch_library_facets", section: "tv" });
  await flush();
  const filtered = calls.find(c => decodeURIComponent(c.path) === "feed/library:tv:az");
  assert.deepEqual(Object.fromEntries(new URLSearchParams(filtered.search)),
    { page: "2", watch: "in_progress", genre: "Sci-Fi & Fantasy", tag: "50% näher", source: "adapter:jf/1" });
  assert.equal(calls.find(c => decodeURIComponent(c.path) === "feed/library:all").search, "?page=1");
  assert.equal(requests("feed/trending_tv")[0].search, "?page=1", "only Library feeds can be filtered");

  const facets = requests("library/facets");
  assert.equal(facets.length, 1);
  assert.equal(facets[0].search, "?section=tv");
  assert.equal(facets[0].headers["X-Velvet-Profile"], sam);
  assert.equal(facets[0].headers["X-Velvet-Device"], device);
  assert.equal(facets[0].cache, "no-store");
  assert.deepEqual(feeds.filter(f => f.kind === ABI.FeedKind.library_facets), [
    { kind: ABI.FeedKind.library_facets, data: { section: "tv", genres: ["Noir"] } }]);
});

test("an older Library page or facet list never reaches the engine after a newer one was asked for", async () => {
  const { start, server, feeds, executeCommand, connectBrain } = shell(sam);
  await start();
  const waiting = [];
  server.route = req => {
    if (!/^(feed|library)/.test(req.path)) return;
    const pending = Promise.withResolvers();
    waiting.push(pending);
    return pending.promise;
  };
  const page = { feed: "library:all" };
  const shown = kind => feeds.filter(f => f.kind === ABI.FeedKind[kind]);
  // Everything, its next page, then only what is unwatched: one feed key for all three.
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1 });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 2, append: true });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, watch: "unwatched" });
  await flush();
  assert.equal(waiting.length, 3);
  waiting[2].resolve(response({ ...page, items: [{ id: "movie:2" }] }));
  waiting[0].resolve(response({ ...page, items: [{ id: "movie:1" }] }));
  waiting[1].resolve({ ok: false, status: 500, text: async () => "" });
  await flush();
  assert.deepEqual(shown("feed").map(f => f.failed || f.data.items[0].id), ["movie:2"]);

  executeCommand({ cmd: "fetch_library_facets", section: "all" });
  executeCommand({ cmd: "fetch_library_facets", section: "movies" });
  await flush();
  waiting[4].resolve({ ok: false, status: 500, text: async () => "" });
  waiting[3].resolve(response({ section: "all" }));
  await flush();
  assert.deepEqual(shown("library_facets"), [{ kind: ABI.FeedKind.library_facets, failed: true }]);

  // Nor does one asked for by the previous viewer.
  executeCommand({ cmd: "fetch_library_facets", section: "all" });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1 });
  await flush();
  server.route = () => null;
  server.active = "guest";
  await connectBrain("http://brain.test:7575/");
  await flush();
  const before = feeds.length;
  waiting[5].resolve(response({ section: "all", tags: ["Private"] }));
  waiting[6].resolve(response({ ...page, items: [{ id: "movie:9" }] }));
  await flush();
  assert.ok(!feeds.slice(before).some(f => f.kind === ABI.FeedKind.library_facets || f.kind === ABI.FeedKind.feed));
});

test("a watch-filtered Library page waits for the progress just reported; other pages do not", async () => {
  const { start, server, calls, brain, executeCommand } = shell(sam);
  await start();
  const saved = Promise.withResolvers();
  server.route = req => req.path === "progress" && saved.promise;
  brain.postProgress({ media_id: "movie:1", position_secs: 90, percent: 95, watched: true });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, watch: "unwatched" });
  await flush();
  const pages = () => calls.filter(c => c.path.startsWith("feed/")).length;
  assert.equal(pages(), 0);
  saved.resolve(response({ applied: true }));
  await flush();
  assert.equal(pages(), 1);
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, genre: "Noir" });
  await flush();
  assert.equal(pages(), 2);
});

test("every watched change tells the engine once, whatever its scope", async () => {
  const { start, actions, handleWsEvent } = shell(sam);
  await start();
  const before = actions().length;
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:7", kind: "series", scope: "episode", season: 1, episode: 2, watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "series:7", kind: "series", scope: "title", watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: sam, media_id: "movie:7", kind: "movie", scope: "title", watched: true });
  handleWsEvent({ type: "watched_changed", viewer_id: "household", media_id: "series:7", kind: "series", scope: "title", watched: true });
  assert.deepEqual(actions().slice(before).map(a => [a.action, a.media_id]),
    [["watch_changed", "series:7"], ["watch_changed", "series:7"], ["external_watched", "movie:7"]]);
});

test("the Filter pill, its menu and the no-match wall render from the snapshot and answer the pointer", () => {
  const { state, frame, el, renderBrowse, renderOverlays, renderHints } = shell();
  frame.section = ABI.Section.library;
  frame.focus_zone = ABI.FocusZone.top_tabs;
  const tabs = ["All", "Movies"].map((label, id) => ({ label, id }));
  const browse = { tabs, tab: 0, initial_loaded: true, library_sort: "recent", library_sort_label: "Recent",
    library_filter: { label: "Filter", active: false, focused: false }, library_no_match: null };
  const show = patch => renderBrowse(state.snapshots.browse = { ...browse, ...patch });
  const pill = () => el("tab-bar").children[3];
  show({});
  assert.equal(pill().textContent, "Filter");
  assert.doesNotMatch(pill().className, /active|focused/);
  assert.deepEqual(pill().dataset, { z: String(ABI.FocusZone.top_tabs), i: "3" });
  show({ library_filter: { label: "<Noir>", active: true, focused: true } });
  assert.equal(pill().textContent, "<Noir>");
  assert.match(pill().className, /tab-filter active focused/);
  renderHints();
  assert.match(el("hints-bar").children.map(c => c.children[0].textContent + c.textContent).join("|"), /OK/);
  // Continue Watching has neither pill.
  show({ library_sort: null, library_filter: null });
  assert.equal(el("tab-bar").children.length, 2);

  show({ library_no_match: { title: "No titles match these filters", body: "Press OK to clear filters." } });
  assert.equal(el("empty-title").textContent, "No titles match these filters");
  assert.equal(el("empty-body").textContent, "Press OK to clear filters.");
  assert.deepEqual({ ...el("wall-empty").dataset }, { z: String(ABI.FocusZone.top_tabs), i: "0" });
  show({});
  assert.equal(el("empty-title").textContent, "Your library is empty");
  assert.deepEqual({ ...el("wall-empty").dataset }, {});

  const menu = (row, cursor, selected) => ({ library_filter: { pointer: false, rows: [
    { id: "status", title: "STATUS", base: 0, cursor: row ? 0 : cursor, selected: row ? 0 : selected, focused: !row, options: ["All", "Unwatched", "In Progress"] },
    { id: "genre", title: "GENRE", base: 1024, cursor: row ? cursor : 0, selected: row ? selected : 0, focused: !!row, options: ["All", "Noir"] },
    { id: "clear", title: "Clear filters", base: 4096, cursor: 0, selected: 0, focused: false, options: ["Clear filters"] },
  ] } });
  renderOverlays(menu(1, 1, 0));
  assert.equal(el("modal-library-filter").hidden, false);
  const word = (row, i) => el("library-filter-rows").children[row].children[1].children[0].children[i];
  assert.equal(el("library-filter-rows").children.length, 3);
  assert.equal(word(1, 1).children[0].textContent, "Noir");
  assert.match(word(1, 1).className, /focused/);
  assert.match(word(1, 0).className, /picked/);
  assert.deepEqual({ ...word(1, 1).dataset }, { z: String(ABI.FocusZone.library_filter), i: "1025" });
  assert.deepEqual({ ...word(2, 0).dataset }, { z: String(ABI.FocusZone.library_filter), i: "4096" });
  assert.doesNotMatch(word(2, 0).className, /picked/);
  // A focus move keeps the same elements.
  const kept = word(1, 1);
  renderOverlays(menu(0, 2, 1));
  assert.equal(word(1, 1), kept);
  assert.doesNotMatch(kept.className, /focused/);
  assert.match(word(0, 2).className, /focused/);
  assert.match(word(0, 1).className, /picked/);
  renderOverlays({});
  assert.equal(el("modal-library-filter").hidden, true);
});

test("a first page in any section orphans every older answer, and each answer carries its request's gen", async () => {
  const { start, server, feeds, executeCommand } = shell(sam);
  await start();
  const waiting = [];
  server.route = req => {
    if (!req.path.startsWith("feed/")) return;
    const pending = Promise.withResolvers();
    waiting.push(pending);
    return pending.promise;
  };
  const failed = { ok: false, status: 500, text: async () => "" };
  const shown = () => feeds.filter(f => f.kind === ABI.FeedKind.feed).map(f => [f.failed ? "failed" : f.data.feed, f.arg]);
  // Trending, then Library before it answered: Trending's failure is not Library's.
  executeCommand({ cmd: "load_feed", feed: "trending_movies", page: 1, append: false, gen: 1 });
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, append: false, gen: 2 });
  await flush();
  waiting[1].resolve(response({ feed: "library:all", items: [] }));
  await flush();
  waiting[0].resolve(failed);
  await flush();
  assert.deepEqual(shown(), [["library:all", 4]]);

  // And the other way round, with a page that succeeds late.
  executeCommand({ cmd: "load_feed", feed: "library:all", page: 2, append: true, gen: 2 });
  executeCommand({ cmd: "load_feed", feed: "popular_movies", page: 1, append: false, gen: 3 });
  await flush();
  waiting[3].resolve(failed);
  waiting[2].resolve(response({ feed: "library:all", items: [] }));
  await flush();
  assert.deepEqual(shown().slice(1), [["failed", 6]]);

  executeCommand({ cmd: "load_feed", feed: "popular_movies", page: 2, append: true, gen: 3 });
  await flush();
  waiting[4].resolve(response({ feed: "popular_movies", items: [] }));
  await flush();
  assert.deepEqual(shown().slice(2), [["popular_movies", 7]]);
});

test("a watch-filtered page waits for every report of this viewer and for none of the last one's", async () => {
  const { start, server, calls, brain, executeCommand, connectBrain } = shell(sam);
  await start();
  const reports = new Map();
  server.route = req => {
    if (req.path !== "progress") return;
    const pending = Promise.withResolvers();
    reports.set(req.body.media_id, pending);
    return pending.promise;
  };
  const pages = () => calls.filter(c => c.path.startsWith("feed/")).length;
  const load = () => executeCommand({ cmd: "load_feed", feed: "library:all", page: 1, watch: "unwatched" });
  brain.postProgress({ media_id: "movie:1", position_secs: 90, percent: 95, watched: true });
  brain.postProgress({ media_id: "movie:2", position_secs: 10, percent: 5, watched: false });
  load();
  await flush();
  reports.get("movie:2").resolve(response({ applied: true }));
  await flush();
  assert.equal(pages(), 0, "the newest report alone is not enough");
  reports.get("movie:1").reject(new TypeError("offline")); // a lost report ends the wait as well
  await flush();
  assert.equal(pages(), 1);

  const left = brain.viewer;
  brain.postProgress({ media_id: "movie:3", position_secs: 90, percent: 95, watched: true });
  await flush();
  server.active = "household";
  await connectBrain("http://brain.test:7575/");
  await flush();
  assert.notEqual(brain.viewer, left);
  brain.postProgress({ media_id: "movie:4", position_secs: 90, percent: 95, watched: true }, true, left);
  load();
  await flush();
  assert.equal(pages(), 2);
});

test("the next viewer never finds the last one's tags and sources in the page", async () => {
  const { start, server, el, connectBrain, renderOverlays } = shell(sam);
  await start();
  const menu = tag => ({ library_filter: { pointer: false, rows: [
    { id: "tag", title: "TAG", base: 2048, cursor: 0, selected: 0, focused: true, options: ["All", tag] }] } });
  renderOverlays(menu("Private"));
  assert.equal(el("modal-library-filter").hidden, false);
  assert.equal(el("library-filter-rows").children.length, 1);
  server.active = "guest";
  await connectBrain("http://brain.test:7575/");
  await flush();
  assert.equal(el("modal-library-filter").hidden, true);
  assert.equal(el("library-filter-rows").children.length, 0);
  // The same rows are built again rather than taken for drawn.
  renderOverlays(menu("Private"));
  assert.equal(el("library-filter-rows").children.length, 1);
});

test("a title another screen removed from history leaves the engine too; this TV's own removal is told once", async () => {
  const { start, server, actions, handleWsEvent, executeCommand } = shell(sam);
  await start();
  const since = before => actions().slice(before).filter(a => a.action !== "radar").map(a => [a.action, a.media_id]);
  let before = actions().length;
  const removed = media_id => handleWsEvent({ type: "history_removed", viewer_id: sam, media_id });
  removed("movie:7");
  handleWsEvent({ type: "history_removed", viewer_id: "household", media_id: "movie:8" });
  assert.deepEqual(since(before), [["external_remove", "movie:7"]]);

  // The Brain broadcasts before it replies.
  const reply = Promise.withResolvers();
  server.route = req => req.path === "history/remove" && reply.promise;
  before = actions().length;
  const done = executeCommand({ cmd: "remove_history", media_id: "movie:9" });
  await flush();
  removed("movie:9");
  assert.deepEqual(since(before), []);
  reply.resolve(response({ removal_id: "r", removed_rows: 1 }));
  await done;
  await flush();
  assert.deepEqual(since(before), [["remove", "movie:9"]]);
  before = actions().length;
  removed("movie:9");
  assert.deepEqual(since(before), [["external_remove", "movie:9"]], "a later removal is someone else's");
});

test("another screen's progress tells the engine only when it moves the title between watch states", async () => {
  const { start, actions, handleWsEvent } = shell(sam);
  await start();
  let second = 0;
  const report = (media_id, fields) => {
    const before = actions().length;
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: { media_id, duration_secs: 6000, watched: false,
      last_played: new Date(Date.UTC(2026, 11, 1, 20, 0, second++)).toISOString(), ...fields } });
    return actions().slice(before).map(a => [a.action, a.media_id]);
  };
  const film = (position_secs, watched = false) =>
    report("movie:7", { kind: "movie", position_secs, percent: position_secs / 60, watched });
  assert.deepEqual(film(30), [["watch_changed", "movie:7"]], "the first heard of it");
  assert.deepEqual(film(40), [], "under 1% is no resume point yet");
  assert.deepEqual(film(90), [["watch_changed", "movie:7"]]);
  assert.deepEqual(film(100), []);
  assert.deepEqual(film(5900, true), [["external_watched", "movie:7"]]);

  const episode = (number, percent, watched = false) =>
    report("series:7", { kind: "series", season: 1, episode: number, position_secs: percent * 60, percent, watched });
  assert.deepEqual(episode(1, 50), [["watch_changed", "series:7"]]);
  assert.deepEqual(episode(1, 60), []);
  assert.deepEqual(episode(1, 99, true), [["watch_changed", "series:7"]]);
  assert.deepEqual(episode(2, 20), [["watch_changed", "series:7"]]);
});

test("Undo on another screen brings a series back to an In Progress Library, even from under 1%", async () => {
  const { start, server, state, calls, handleWsEvent, executeCommand } = shell(sam);
  // The real core decides whether a history action reloads the wall.
  const host = new coreHost.CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(fs.readFileSync(new URL("../../web-shell/wasm/velvet_core.wasm", import.meta.url)), 0);
  const actions = [], give = host.feed;
  host.feed = function (kind, raw, arg) {
    if (kind === ABI.FeedKind.history_action) actions.push(JSON.parse(raw));
    return give.call(this, kind, raw, arg);
  };
  state.core = host;
  let items = [{ id: "series:7", kind: "series", title: "Seven" }];
  server.route = req => {
    if (req.path === "discovery") return response({ categories: [], library: { enabled: true, library_only: true, sections: ["movies", "tv"] } });
    if (req.path === "library/facets") return response({ section: "all", genres: [], tags: [], sources: [] });
    if (req.path.startsWith("feed/")) return response({ feed: decodeURIComponent(req.path.slice(5)), title: "L", section: "library", page: 1, has_more: false, items });
  };
  // Runs what the core asks for, and returns the watch filter of each Library page among it.
  const settle = async () => {
    const from = calls.length;
    for (let i = 0; i < 5; i++) {
      host.tick(0.016);
      host.drainCommands().forEach(executeCommand);
      await flush();
    }
    return calls.slice(from).filter(c => c.path.startsWith("feed/")).map(c => new URLSearchParams(c.search).get("watch"));
  };
  const sent = async event => {
    const before = actions.length;
    handleWsEvent({ viewer_id: sam, ...event });
    const reloads = await settle();
    return { told: actions.slice(before).filter(a => a.action !== "radar").map(a => [a.action, a.media_id]), reloads };
  };
  const episode = (number, percent, second, watched = false) => sent({ type: "watch_progress", progress: {
    media_id: "series:7", kind: "series", season: 1, episode: number, position_secs: percent * 60, duration_secs: 6000,
    percent, watched, last_played: new Date(Date.UTC(2026, 11, 1, 20, 0, second)).toISOString() } });
  await start();
  await settle();
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.top_tabs, host.readSnapshot(1 << ABI.Region.browse).browse.tabs.length + 1);
  host.pointer(ABI.PointerKind.click, ABI.FocusZone.library_filter, 2);
  assert.deepEqual(await settle(), ["in_progress"]);
  await episode(1, 99, 0, true);
  await episode(2, 0.5, 1);
  assert.equal(host.u32("grid_count"), 1);

  items = [];
  assert.deepEqual(await sent({ type: "history_removed", media_id: "series:7" }),
    { told: [["external_remove", "series:7"]], reloads: ["in_progress"] });
  assert.equal(host.u32("grid_count"), 0);

  // The Brain broadcasts only the latest row it restored, not the watched episode before it.
  items = [{ id: "series:7", kind: "series", title: "Seven" }];
  assert.deepEqual(await episode(2, 0.5, 1), { told: [["watch_changed", "series:7"]], reloads: ["in_progress"] });
  assert.equal(host.u32("grid_count"), 1);
  // The next reports from under 1% change nothing.
  assert.deepEqual(await episode(2, 0.6, 2), { told: [], reloads: [] });
  assert.deepEqual(await episode(2, 0.9, 3), { told: [], reloads: [] });
});

test("a folder card's videos are read for this viewer, after the progress just reported, and answer with their gen", async () => {
  const { start, server, requests, feeds, brain, executeCommand } = shell(sam);
  await start();
  const answers = () => feeds.filter(f => f.kind === ABI.FeedKind.collection);
  const saved = Promise.withResolvers();
  const path = "library/collection/" + encodeURIComponent("collection:home/vidéos");
  server.route = req => req.path === "progress" ? saved.promise : req.path === path && response({ title: "Trips", items: [
    { media_id: "local:a", title: "Alps", duration_secs: 1190, progress: { position_secs: 300, duration_secs: 1190, percent: 25, watched: false } },
    { media_id: "adapter:b", title: "Beach" }] });
  brain.postProgress({ media_id: "local:a", position_secs: 300, percent: 25, watched: false });
  executeCommand({ cmd: "load_collection", id: "collection:home/vidéos", gen: 4 });
  await flush();
  assert.equal(requests(path).length, 0);
  saved.resolve(response({ applied: true }));
  await flush();
  const [req] = requests(path);
  assert.equal(req.headers["X-Velvet-Profile"], sam);
  assert.equal(req.headers["X-Velvet-Device"], device);
  assert.equal(req.cache, "no-store");
  assert.equal(answers().length, 1);
  assert.equal(answers()[0].arg, 4);
  assert.deepEqual(answers()[0].data.items.map(v => v.media_id), ["local:a", "adapter:b"]);

  // Each plays like a film of its own, so the player finds its name, length and place.
  const clip = brain.getIndexedMedia("local:a");
  assert.equal(clip.kind, "movie");
  assert.equal(clip.title, "Alps");
  assert.equal(clip.runtime_mins, 20);
  assert.equal(clip.progress.position_secs, 300);
  assert.equal(brain.getIndexedMedia("adapter:b").title, "Beach");

  server.route = req => req.path === path && response({ error: "not_found" }, 404);
  executeCommand({ cmd: "load_collection", id: "collection:home/vidéos", gen: 5 });
  await flush();
  assert.deepEqual(answers().at(-1), { kind: ABI.FeedKind.collection, data: { missing: true }, arg: 5 });
  server.route = req => req.path === path && response({ error: "offline" }, 503);
  executeCommand({ cmd: "load_collection", id: "collection:home/vidéos", gen: 6 });
  await flush();
  assert.deepEqual(answers().at(-1), { kind: ABI.FeedKind.collection, failed: true, arg: 6 });
});

test("a folder or extras asked for by the previous viewer never reach the next one", async () => {
  const { start, server, feeds, el, connectBrain, applySnapshots, executeCommand } = shell(sam);
  await start();
  const waiting = [];
  server.route = req => {
    if (!/^(library\/collection|media)\//.test(req.path)) return;
    const pending = Promise.withResolvers();
    waiting.push(pending);
    return pending.promise;
  };
  applySnapshots({ collection: { title: "Sam's trips", status: null, can_retry: false, sort_label: "Name",
    items: [{ index: 0, title: "Alps", meta: "20m", still: null, watched: false, resume: false, percent: 0 }] } });
  assert.equal(el("collection-list").children.length, 1);
  executeCommand({ cmd: "load_collection", id: "collection:trips", gen: 1 });
  executeCommand({ cmd: "load_extras", media_id: "movie:7", gen: 1 });
  await flush();
  assert.equal(waiting.length, 2);
  server.route = () => null;
  server.active = "guest";
  await connectBrain("http://brain.test:7575/");
  await flush();
  assert.equal(el("collection-list").children.length, 0);
  assert.equal(el("collection-title").textContent, "");
  waiting[0].resolve(response({ title: "Sam's trips", items: [{ media_id: "local:a" }] }));
  waiting[1].resolve(response({ extras: [{ id: "local:x", title: "Private" }] }));
  await flush();
  assert.ok(!feeds.some(f => f.kind === ABI.FeedKind.collection || f.kind === ABI.FeedKind.extras));
});

test("extras come from the detail that lists them, carry only the extras, and fail silently", async () => {
  const { start, server, calls, feeds, brain, executeCommand } = shell(sam);
  await start();
  const extras = [{ id: "local:x", title: "Making of", kind: "behind_the_scenes", duration_secs: 480 }];
  for (const [cmd, path] of [
    [{ media_id: "movie:7" }, "media/movie:7"],
    [{ media_id: "series:42", show_id: "95396" }, "series/95396"],
    [{ media_id: "work:9", work_id: 77 }, "works/77"],
    [{ media_id: "al:21" }, "works/by-media/al:21"],
  ]) {
    server.route = req => decodeURIComponent(req.path) === path && response({ title: "T", overview: "long", extras });
    executeCommand({ cmd: "load_extras", gen: 3, ...cmd });
    await flush();
    assert.equal(decodeURIComponent(calls.at(-1).path), path);
    assert.equal(calls.at(-1).headers["X-Velvet-Profile"], sam);
    assert.deepEqual(feeds.at(-1), { kind: ABI.FeedKind.extras, data: { extras }, arg: 3 });
  }
  assert.equal(brain.getIndexedMedia("local:x").kind, "movie");
  const before = feeds.length;
  server.route = req => req.path.startsWith("media/") && response({ error: "offline" }, 503);
  executeCommand({ cmd: "load_extras", media_id: "movie:7", gen: 4 });
  await flush();
  assert.equal(feeds.length, before);
});

test("the folder screen renders its videos, sort, empty and retry states, and hints at Resume", () => {
  const { applySnapshots, applyFrameBlock, state, frame, el } = shell();
  frame.screen_mode = ABI.ScreenMode.collection;
  frame.focus_zone = ABI.FocusZone.collection_list;
  frame.clip_idx = 1;
  const items = [
    { index: 0, title: "<Alps>", meta: "20m · Watched", still: "/api/v1/artwork/still/a.jpg", watched: true, resume: false, percent: 0 },
    { index: 1, title: "Beach", meta: "10m · 4m left", still: null, watched: false, resume: true, percent: 60 }];
  const folder = { title: "Trips", status: null, can_retry: false, sort_label: "Date Added", items };
  const show = patch => { applySnapshots({ collection: { ...folder, ...patch } }); applyFrameBlock(); };
  const hints = () => el("hints-bar").children.map(c => c.children[0].textContent + " " + c.children.slice(1).map(x => x.textContent).join("") + (c.textContent || "")).join("|");
  show({});
  assert.equal(el("view-collection").hidden, false);
  assert.equal(el("view-browse").hidden, true);
  assert.equal(el("collection-meta").textContent, "2 videos · 1 watched");
  assert.equal(el("collection-sort").textContent, "Sort: Date Added");
  const rows = el("collection-list").children;
  assert.equal(rows[0].children[1].children[0].textContent, "<Alps>");
  assert.equal(rows[1].children[1].children[2].children[0].style.transform, "scaleX(0.600)");
  assert.deepEqual({ ...rows[1].dataset }, { z: String(ABI.FocusZone.collection_list), i: "1" });
  assert.match(rows[1].className, /focused/);
  assert.doesNotMatch(rows[0].className, /focused/);
  assert.match(hints(), /Resume/);
  // A focus move keeps the same rows and follows with its hint.
  frame.clip_idx = 0;
  applyFrameBlock();
  assert.equal(el("collection-list").children[0], rows[0]);
  assert.match(rows[0].className, /focused/);
  assert.match(hints(), /Play/);
  show({ items: [], sort_label: null, status: "Couldn't load", can_retry: true });
  assert.equal(el("collection-sort").hidden, true);
  assert.equal(el("collection-status").dataset.z, String(ABI.FocusZone.collection_list));
  assert.match(hints(), /Try Again/);
  show({ items: [], sort_label: null, status: "This folder is empty", can_retry: false });
  assert.deepEqual({ ...el("collection-status").dataset }, {});
  assert.equal(state.snapshots.collection.items.length, 0);
});

test("Extras rows show on a film and a show only when there are any, and a folder card offers Open alone", () => {
  const { renderDetail, renderSeries, renderHints, state, frame, el } = shell();
  const clip = { index: 3, title: "Making of", meta: "Behind the Scenes", still: null, watched: false, resume: false, percent: 0 };
  const detail = { item: { id: "movie:7", title: "Seven" }, actions: [], connections: [], extra_idx: 3, extra_count: 5, extras: [clip] };
  renderDetail(detail);
  assert.equal(el("detail-extras-wrap").hidden, false);
  assert.equal(el("detail-extras-count").textContent, "5 extras");
  assert.deepEqual({ ...el("detail-extras").children[0].dataset }, { z: String(ABI.FocusZone.detail_extras), i: "3" });
  renderDetail({ ...detail, extra_count: 0, extras: [] });
  assert.equal(el("detail-extras-wrap").hidden, true);
  assert.equal(el("detail-extras").children.length, 0);

  const series = { title: "Show", seasons: [], episodes: [], extras: [{ ...clip, index: 0 }], extra_idx: 0 };
  renderSeries(series);
  assert.equal(el("series-extras-heading").textContent, "EXTRAS · 1");
  assert.equal(el("series-extras").children[0].dataset.z, String(ABI.FocusZone.series_extras));
  renderSeries({ ...series, extras: [] });
  assert.equal(el("series-extras-heading").hidden, true);
  assert.equal(el("series-extras").children.length, 0);

  frame.section = ABI.Section.library;
  frame.focus_zone = ABI.FocusZone.content_grid;
  const text = node => (node.textContent || "") + (node.children || []).map(text).join(" ");
  state.snapshots.hero = { ok_label: "Open", has_details: false };
  renderHints();
  let shown = el("hints-bar").children.map(text).join("|");
  assert.match(shown, /Open/);
  assert.doesNotMatch(shown, /Details/);
  state.snapshots.hero = { ok_label: "Play", has_details: true };
  renderHints();
  shown = el("hints-bar").children.map(text).join("|");
  assert.match(shown, /Details/);
});

test("with more libraries than fit, whole tabs around the open one show and Sort and Filter stay", () => {
  const { renderBrowse, el } = shell();
  const bar = el("tab-bar");
  const appendChild = bar.appendChild;
  bar.appendChild = function (child) { child.offsetWidth = 150; child.hidden = false; appendChild.call(this, child); };
  bar.clientWidth = 1000;
  Object.defineProperty(bar, "scrollWidth", { get() { return this.children.filter(c => !c.hidden).length * 166; } });
  const long = "A library name nobody would fit on a tab";
  const tabs = Array.from({ length: 10 }, (_, id) => ({ id, label: id === 9 ? long : "Tab " + id }));
  const show = tab => {
    renderBrowse({ tabs, tab, initial_loaded: true, library_sort: "recent", library_sort_label: "Recent",
      library_filter: { label: "Filter", active: false, focused: false } });
    return bar.children.map((c, i) => c.hidden ? -1 : i).filter(i => i >= 0);
  };
  for (const tab of [0, 5, 9]) {
    const visible = show(tab);
    assert.ok(visible.includes(tab), `tab ${tab} is on screen`);
    assert.deepEqual(visible.slice(-2), [10, 11]);
    assert.ok(visible.length < 10);
  }
  assert.ok(bar.children[9].textContent.length <= 26);
  assert.match(bar.children[9].textContent, /…$/);
});

test("a folder or extras that are gone or no longer for this viewer leave the screen, and a lost answer changes nothing", async () => {
  const { start, server, feeds, el, executeCommand } = shell(sam);
  await start();
  const blocked = () => response({ code: "CONTENT_BLOCKED", error: "Not available on this profile." }, 403);
  const gone = () => response({ error: "not_found" }, 404);
  const lost = () => response({ error: "offline" }, 503);
  const answer = async (cmd, gen, reply) => {
    const before = feeds.length;
    server.route = req => /^(library\/collection|media)\//.test(req.path) && reply();
    executeCommand({ ...cmd, gen });
    await flush();
    return feeds.slice(before);
  };
  const folder = { cmd: "load_collection", id: "collection:trips" };
  const extras = { cmd: "load_extras", media_id: "movie:7" };
  const missing = arg => [{ kind: ABI.FeedKind.collection, data: { missing: true }, arg }];
  const none = arg => [{ kind: ABI.FeedKind.extras, data: { extras: [] }, arg }];
  assert.deepEqual(await answer(folder, 1, blocked), missing(1));
  assert.equal(el("toast").textContent, "Not available on this profile.");
  assert.deepEqual(await answer(folder, 2, gone), missing(2));
  assert.deepEqual(await answer(folder, 3, lost), [{ kind: ABI.FeedKind.collection, failed: true, arg: 3 }]);
  assert.deepEqual(await answer(extras, 4, blocked), none(4));
  assert.deepEqual(await answer(extras, 5, gone), none(5));
  assert.deepEqual(await answer(extras, 6, lost), []);
});

test("an older answer for a folder or extras never puts back the bookmark a newer one brought", async () => {
  const { start, server, feeds, brain, timers, executeCommand } = shell(sam);
  await start();
  const waiting = [];
  server.route = req => {
    if (!/^(library\/collection|media)\//.test(req.path)) return;
    waiting.push(Promise.withResolvers());
    return waiting.at(-1).promise;
  };
  const at = secs => secs ? { progress: { position_secs: secs, percent: 20, watched: false } } : {};
  for (const [cmd, kind, id, body] of [
    [{ cmd: "load_collection", id: "collection:trips" }, "collection", "local:a", secs => ({ items: [{ media_id: "local:a", title: "Alps", ...at(secs) }] })],
    [{ cmd: "load_extras", media_id: "movie:7" }, "extras", "local:x", secs => ({ extras: [{ id: "local:x", title: "Making of", ...at(secs) }] })],
  ]) {
    waiting.length = 0;
    timers.clear();
    const before = feeds.length;
    executeCommand({ ...cmd, gen: 1 });
    await flush();
    executeCommand({ ...cmd, gen: 2 });
    await flush();
    assert.equal(waiting.length, 2);
    assert.equal([...timers.values()].filter(t => t.ms === 10000).length, 2, "both give up after ten seconds");
    waiting[1].resolve(response(body(100)));
    await flush();
    waiting[0].resolve(response(body(0)));
    await flush();
    assert.equal(brain.getIndexedMedia(id).progress.position_secs, 100);
    assert.deepEqual(feeds.slice(before).map(f => [f.kind, f.arg]), [[ABI.FeedKind[kind], 2]]);
  }
});

test("the newest read of a clip keeps its bookmark, whichever of extras, show or work asked", async () => {
  const at = secs => secs ? { progress: { position_secs: secs, percent: 20, watched: false } } : {};
  const extras = { cmd: "load_extras", media_id: "series:42", show_id: "95396", gen: 1 };
  const show = { cmd: "load_series", tmdb_id: 95396 };
  const work = { cmd: "load_work", work_id: 77, media_id: "work:77" };
  const body = secs => ({ item: { id: "series:95396", kind: "series", title: "Show" }, seasons: [], episodes: [],
    work_id: 77, units: [], extras: [{ id: "local:x", title: "Making of", ...at(secs) }] });
  for (const [older, newer] of [[extras, show], [extras, work], [show, extras], [work, extras]]) {
    for (const [oldSecs, newSecs] of [[0, 100], [300, 100], [300, 0]]) {
      const { start, server, feeds, brain, executeCommand } = shell(sam);
      await start();
      const waiting = [];
      server.route = req => {
        if (!/^(series|works)\//.test(req.path)) return;
        waiting.push(Promise.withResolvers());
        return waiting.at(-1).promise;
      };
      executeCommand(older);
      await flush();
      executeCommand(newer);
      await flush();
      const name = `${older.cmd} ${oldSecs}, then ${newer.cmd} ${newSecs}`;
      assert.equal(waiting.length, 2, name);
      const place = progress => progress?.position_secs ?? 0;
      const before = feeds.length;
      waiting[1].resolve(response(body(newSecs)));
      await flush();
      assert.equal(place(brain.getIndexedMedia("local:x").progress), newSecs, name);
      waiting[0].resolve(response(body(oldSecs)));
      await flush();
      assert.equal(place(brain.getIndexedMedia("local:x").progress), newSecs, name);
      // The older answer still reaches the screen that asked, with the same place.
      const shown = feeds.slice(before).filter(f => f.data?.extras);
      assert.equal(shown.length, 2, name);
      for (const f of shown) assert.equal(place(f.data.extras[0].progress), newSecs, name);
    }
  }
});

test("another screen's place in a known clip reaches the engine with every report, older ones left out", async () => {
  const { start, server, actions, brain, handleWsEvent, executeCommand } = shell(sam);
  await start();
  server.route = req => req.path.startsWith("media/") && response({ extras: [{ id: "local:x", title: "Making of" }] });
  const report = (media_id, percent, second) => {
    const before = actions().length;
    handleWsEvent({ type: "watch_progress", viewer_id: sam, progress: { media_id, kind: "movie", position_secs: percent * 6,
      duration_secs: 600, percent, watched: false, last_played: new Date(Date.UTC(2026, 11, 1, 20, 0, second)).toISOString() } });
    return actions().slice(before).map(a => [a.action, a.media_id, a.latest_progress?.percent]);
  };
  executeCommand({ cmd: "load_extras", media_id: "movie:7", gen: 1 });
  await flush();
  assert.deepEqual(report("local:x", 20, 1), [["watch_changed", "local:x", undefined], ["clip_progress", "local:x", 20]]);
  assert.deepEqual(report("local:x", 60, 3), [["clip_progress", "local:x", 60]]);
  assert.deepEqual(report("local:x", 40, 2), [], "it was sent before the last one");
  assert.equal(brain.getIndexedMedia("local:x").progress.position_secs, 360);
  report("movie:7", 20, 4);
  assert.deepEqual(report("movie:7", 60, 5), [], "not a clip");
});

test("tabs drawn while Browse is hidden are fitted once it is on screen", () => {
  const { applySnapshots, applyFrameBlock, frame, el } = shell();
  const bar = el("tab-bar");
  const appendChild = bar.appendChild;
  bar.appendChild = function (child) { child.offsetWidth = 150; child.hidden = false; appendChild.call(this, child); };
  const onScreen = () => !el("view-browse").hidden;
  Object.defineProperty(bar, "clientWidth", { get: () => onScreen() ? 1000 : 0 });
  Object.defineProperty(bar, "scrollWidth", { get() { return onScreen() ? this.children.filter(c => !c.hidden).length * 166 : 0; } });
  const browse = { tabs: Array.from({ length: 10 }, (_, id) => ({ id, label: "Tab " + id })), tab: 5, initial_loaded: true,
    library_sort: "recent", library_sort_label: "Recent", library_filter: { label: "Filter", active: false, focused: false } };
  const shown = () => bar.children.map((c, i) => c.hidden ? -1 : i).filter(i => i >= 0);
  frame.section = ABI.Section.library;
  frame.screen_mode = ABI.ScreenMode.detail;
  applyFrameBlock();
  applySnapshots({ browse });
  applyFrameBlock();
  assert.equal(shown().length, 12);
  frame.screen_mode = ABI.ScreenMode.browse;
  applyFrameBlock();
  assert.ok(shown().length < 10);
  assert.ok(shown().includes(5));
  assert.deepEqual(shown().slice(-2), [10, 11]);
  // Fitted once, not on every frame.
  bar.children[0].hidden = false;
  applyFrameBlock();
  assert.equal(bar.children[0].hidden, false);
});

// ---------------- Smart playlists in Collections ----------------

const playlist = id => ({ id, label: id, feed: "library:shelf:" + id });
const withShelves = (...ids) => ({ categories: [shelf("trending_movies")],
  library: { enabled: true, sections: ["movies"], has_collections: true, shelves: ids.map(playlist) } });

const shelfShell = async () => {
  const tv = shell(sam);
  tv.catalog = withShelves("new", "noir");
  tv.route = req => req.path === "discovery" ? response(tv.catalog)
    : req.path === "anime/discovery" && response({ categories: [{ ...shelf("lens:season"), section: "anime" }] });
  tv.server.route = tv.route;
  tv.fed = () => tv.feeds.filter(f => f.kind === ABI.FeedKind.discovery).map(f => f.data);
  tv.settle = async () => { for (let i = 0; i < 6; i++) await flush(); };
  tv.watched = async () => { tv.executeCommand({ cmd: "load_discovery", after_watching: true }); await tv.settle(); };
  await tv.start();
  await tv.settle();
  return tv;
};

test("watching something asks for the playlists again, and the engine hears of it only when they changed", async () => {
  const tv = await shelfShell();
  const fed = tv.fed().length;
  const reads = () => ["discovery", "anime/discovery"].map(path => tv.requests(path).length);
  const [base, anime] = reads();
  await tv.watched();
  assert.deepEqual(reads(), [base + 1, anime], "the anime catalog does not go by what was watched");
  assert.equal(tv.fed().length, fed, "nothing came or went");

  tv.catalog = withShelves("noir");
  await tv.watched();
  assert.equal(tv.fed().length, fed + 1);
  const now = tv.fed().at(-1);
  assert.equal(now.after_watching, true);
  assert.deepEqual(now.library.shelves.map(s => s.id), ["noir"]);
  assert.deepEqual(now.categories.map(c => c.id), ["trending_movies", "lens:season"], "the rest of the catalog stays");

  // No answer changes nothing.
  tv.server.route = req => req.path === "discovery" && response({ error: "down" }, 503);
  await tv.watched();
  assert.equal(tv.fed().length, fed + 1);
  tv.server.route = tv.route;

  // Read for any other reason, the catalog always reaches the engine, and says nothing of watching.
  tv.executeCommand({ cmd: "load_discovery" });
  await tv.settle();
  assert.equal(tv.fed().length, fed + 2);
  assert.ok(!("after_watching" in tv.fed().at(-1)));
});

test("a list that came or went with the playlists makes it a new catalog, whole and in one step", async () => {
  const tv = await shelfShell();
  const fed = tv.fed().length;
  const anime = tv.requests("anime/discovery").length;
  // The playlists are the same, so nothing else would tell.
  tv.catalog = { ...tv.catalog, categories: [shelf("trending_movies"), shelf("addoncat:lists:movie:top")] };
  await tv.watched();
  assert.equal(tv.requests("anime/discovery").length, anime + 1);
  assert.equal(tv.fed().length, fed + 1);
  const now = tv.fed().at(-1);
  assert.deepEqual(now.categories.map(c => c.id), ["trending_movies", "addoncat:lists:movie:top", "lens:season"]);
  assert.ok(!("after_watching" in now));

  // That is what the next one is compared with.
  await tv.watched();
  assert.equal(tv.fed().length, fed + 1);
  assert.equal(tv.requests("anime/discovery").length, anime + 1);
});

test("a retry for a cold addon that is asked later than the playlists has the last word on them", async () => {
  const tv = await shelfShell();
  tv.document.hidden = false;
  tv.catalog = { ...withShelves("new", "noir"), addon_catalogs_warming: true };
  tv.executeCommand({ cmd: "load_discovery" });
  await tv.settle();
  const older = Promise.withResolvers();
  tv.server.route = req => req.path === "discovery" ? older.promise : tv.route(req);
  await tv.watched();
  const fed = tv.fed().length;
  tv.catalog = withShelves("noir");
  tv.server.route = tv.route;
  const [id, retry] = [...tv.timers].find(([, timer]) => timer.ms === 2500);
  tv.timers.delete(id);
  retry.fn();
  await tv.settle();
  older.resolve(response(withShelves("new")));
  await tv.settle();
  assert.deepEqual(tv.fed().slice(fed).map(c => c.library.shelves.map(s => s.id)), [["noir"]]);
});

test("the playlists are read after the progress just reported, and an older catalog never replaces them", async () => {
  const tv = await shelfShell();
  const saved = Promise.withResolvers();
  const held = [];
  tv.server.route = req => {
    if (req.path === "progress") return saved.promise;
    if (req.path !== "discovery") return;
    const answer = Promise.withResolvers();
    held.push(answer);
    return answer.promise;
  };
  const before = tv.requests("discovery").length;
  tv.brain.postProgress({ media_id: "movie:1", position_secs: 90, percent: 95, watched: true });
  await tv.watched();
  assert.equal(tv.requests("discovery").length, before);
  tv.executeCommand({ cmd: "load_feed", feed: "library:shelf:new", page: 1 });
  tv.executeCommand({ cmd: "fetch_library_facets", section: "shelf:new" });
  await tv.settle();
  const asked = prefix => tv.calls.filter(c => c.path.startsWith(prefix)).length;
  assert.deepEqual([asked("feed/"), asked("library/facets")], [0, 0], "a playlist may go by that report as well");

  // A whole catalog is on its way, asked for before the report arrived.
  tv.executeCommand({ cmd: "load_discovery" });
  await tv.settle();
  assert.equal(held.length, 1);
  const fed = tv.fed().length;
  saved.resolve(response({ applied: true }));
  await tv.settle();
  assert.deepEqual([asked("feed/"), asked("library/facets")], [1, 1]);
  assert.equal(held.length, 2);
  held[1].resolve(response(withShelves("noir")));
  await tv.settle();
  held[0].resolve(response(withShelves("new", "noir")));
  await tv.settle();
  assert.deepEqual(tv.fed().slice(fed).map(c => c.library.shelves.map(s => s.id)), [["noir"]]);
});

test("the playlists of the previous viewer never reach the next one", async () => {
  const tv = await shelfShell();
  const held = Promise.withResolvers();
  tv.server.route = req => req.path === "discovery" && held.promise;
  await tv.watched();
  const fed = tv.fed().length;
  tv.server.route = req => req.path === "discovery" && response({ categories: [] });
  tv.executeCommand(select("household"));
  await tv.settle();
  held.resolve(response(withShelves("secret")));
  await tv.settle();
  assert.doesNotMatch(JSON.stringify(tv.fed().slice(fed)), /secret/);
});

test("a row of places that went before it was on screen is not measured on every frame", () => {
  const { applySnapshots, applyFrameBlock, state, frame, el } = shell();
  let reads = 0;
  Object.defineProperty(el("category-strip-wrap"), "clientWidth", { get: () => { reads += 1; return 0; } });
  const browse = { tabs: [{ id: 0, label: "Collections" }], tab: 0, initial_loaded: true, library_sort: "playlist",
    library_sort_label: "Playlist", library_filter: { label: "Filter", active: false, focused: false },
    strip: [{ id: "", label: "Folders" }, { id: "a", label: "a" }], strip_idx: 0 };
  frame.section = ABI.Section.library;
  frame.screen_mode = ABI.ScreenMode.detail;
  applyFrameBlock();
  applySnapshots({ browse });
  assert.equal(state._placesNeedFit, true);
  applySnapshots({ browse: { ...browse, strip: [] } });
  assert.equal(state._placesNeedFit, false);
  frame.screen_mode = ABI.ScreenMode.browse;
  for (const needFit of [false, true]) {
    state._placesNeedFit = needFit;
    reads = 0;
    for (let i = 0; i < 5; i++) applyFrameBlock();
    assert.equal(reads, 0);
  }
});

test("the places in Collections are whole pills around the open one, fitted once Browse is on screen", () => {
  const { applySnapshots, applyFrameBlock, renderHints, state, frame, el } = shell();
  const row = el("category-strip");
  const appendChild = row.appendChild;
  row.appendChild = function (child) { child.offsetWidth = 186; child.hidden = false; appendChild.call(this, child); };
  Object.defineProperty(el("category-strip-wrap"), "clientWidth", { get: () => el("view-browse").hidden ? 0 : 986 });
  const strip = ["", "a", "b", "c", "d", "e", "f", "g"].map(id => ({ id, label: id || "Folders" }));
  const browse = { tabs: [{ id: 0, label: "Collections" }], tab: 0, initial_loaded: true, library_sort: "playlist",
    library_sort_label: "Playlist", library_filter: { label: "Filter", active: false, focused: false }, strip, strip_idx: 4 };
  const shown = () => row.children.map((c, i) => c.hidden ? -1 : i).filter(i => i >= 0);
  frame.section = ABI.Section.library;
  frame.focus_zone = ABI.FocusZone.category_strip;
  frame.screen_mode = ABI.ScreenMode.detail;
  applyFrameBlock();
  applySnapshots({ browse });
  applyFrameBlock();
  assert.equal(shown().length, 8);
  frame.screen_mode = ABI.ScreenMode.browse;
  applyFrameBlock();
  // Five pills of 186 and their gaps are exactly as wide as the row.
  assert.deepEqual(shown(), [1, 2, 3, 4, 5]);
  assert.match(row.children[4].className, /strip-place active/);
  assert.deepEqual({ ...row.children[4].dataset }, { z: String(ABI.FocusZone.category_strip), i: "4" });
  assert.equal(el("tab-bar").children[1].textContent, "Sort: Playlist");
  assert.equal(el("empty-title").textContent, "Nothing on this shelf right now");
  const kept = row.children[5];
  for (const [at, want] of [[7, [3, 4, 5, 6, 7]], [0, [0, 1, 2, 3, 4]]]) {
    applySnapshots({ browse: { ...browse, strip_idx: at } });
    assert.deepEqual(shown(), want);
  }
  assert.equal(row.children[5], kept, "moving along the row keeps its elements");
  assert.equal(el("empty-title").textContent, "Your library is empty");

  const hints = () => { renderHints(); return el("hints-bar").children.map(c => c.children[0].textContent).join("|"); };
  assert.equal(hints(), "Left / Right|Up|Down");
  state.snapshots.browse = { ...browse, library_no_match: { title: "No titles match these filters", body: "Press OK to clear filters." } };
  assert.match(hints(), /^OK\|/);

  // Without playlists there is no row, and the wall is back up.
  applySnapshots({ browse: { ...browse, strip: [], strip_idx: 0 } });
  assert.equal(el("category-strip-wrap").hidden, true);
  // Another section's strip is words again.
  applySnapshots({ browse: { ...browse, library_sort: null, library_filter: null, strip: strip.slice(1), strip_idx: 0 } });
  assert.match(row.children[0].className, /strip-word/);
});
