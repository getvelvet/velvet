import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const WEBOS_DIR = path.resolve(import.meta.dirname, "..");
const SHELL_DIR = path.resolve(import.meta.dirname, "../../web-shell");

function loadScript(ctx, rel) {
  const full = path.join(rel === "js/platform.js" ? WEBOS_DIR : SHELL_DIR, rel);
  vm.runInContext(fs.readFileSync(full, "utf8"), ctx, { filename: full });
}

test("platform.js splits lanUp from internetUp so ISP outages do not mark LAN offline", () => {
  let cb = null;
  const ctx = vm.createContext({
    console,
    PalmServiceBridge: function () {
      this.call = () => {};
      Object.defineProperty(this, "onservicecallback", {
        set(fn) { cb = fn; },
      });
    },
  });
  ctx.window = ctx;
  loadScript(ctx, "js/platform.js");

  const events = [];
  ctx.VelvetPlatform.subscribeNetwork((ev) => events.push(ev));
  assert.equal(typeof cb, "function");

  // LAN Wi-Fi connected, ISP internet down:
  cb(JSON.stringify({
    wifi: { state: "connected", ipAddress: "192.168.68.70" },
    wired: { state: "disconnected" },
    isInternetConnectionAvailable: false,
  }));
  assert.equal(events.length, 1);
  assert.equal(events[0].lanUp, true);
  assert.equal(events[0].internetUp, false);
  assert.equal(events[0].online, false);

  // TV completely disconnected from Wi-Fi and Ethernet:
  cb(JSON.stringify({
    wifi: { state: "disconnected" },
    wired: { state: "disconnected" },
    isInternetConnectionAvailable: false,
  }));
  assert.equal(events[1].lanUp, false);
  assert.equal(events[1].internetUp, false);
});

test("player.js ignores stalled while advancing and defers code 4 error classification to shell", async () => {
  const listeners = Object.create(null);
  const video = {
    style: {},
    currentTime: 343.5,
    duration: 5572,
    paused: false,
    seeking: false,
    error: null,
    buffered: { length: 1, start: () => 300, end: () => 360 },
    addEventListener(name, fn) {
      listeners[name] = listeners[name] || [];
      listeners[name].push(fn);
    },
    removeEventListener() {},
    load() {},
    play() { return Promise.resolve(); },
    pause() {},
    removeAttribute() {},
  };
  const outcomes = [];
  const stateChanges = [];
  const playbackErrors = [];

  const ctx = vm.createContext({
    console,
    Date,
    setTimeout,
    clearTimeout,
    setInterval: () => 1,
    clearInterval: () => {},
    VelvetBrain: { isSafeHttpUrl: () => true },
  });
  ctx.window = ctx;
  loadScript(ctx, "js/player.js");

  const player = new ctx.VelvetStarfishPlayer({
    video,
    brain: {
      viewer: { id: "household" },
      postPlaybackOutcome: (body) => outcomes.push(body),
      postProgress: () => Promise.resolve(null),
      getDirectTracks: () => Promise.resolve(null),
      releaseStream: () => {},
    },
    onStateChange: (st) => stateChanges.push(st),
    onPlaybackError: (info) => {
      playbackErrors.push(info);
      return true; // shell handles diagnosis/hold
    },
  });

  await player.start({
    url: "http://192.168.68.65:7420/api/v1/streams/lan/tok/movie.mkv",
    playbackId: "pb-1",
    streamRoute: "brain_online",
    mediaId: "movie:13398",
    title: "Tokyo Godfathers",
    startSecs: 340,
  });
  // Advance playback and clear buffering via playing event.
  for (const fn of listeners.playing || []) fn();
  for (const fn of listeners.timeupdate || []) fn();
  assert.equal(player.buffering, false);
  assert.equal(player.lastGoodPos, 343.5);

  // `stalled` must NOT flip buffering=true on webOS.
  stateChanges.length = 0;
  for (const fn of listeners.stalled || []) fn();
  assert.equal(player.buffering, false);
  assert.equal(stateChanges.length, 0);

  // Code 4 error (ambiguous load/network): must NOT immediately send decoder_error
  // when shell intercepts via onPlaybackError returning true.
  video.currentTime = 0; // Starfish resets currentTime on error
  video.error = { code: 4 };
  for (const fn of listeners.error || []) fn();
  assert.equal(outcomes.length, 0, "must not poison decoder_error before shell diagnosis");
  assert.equal(playbackErrors.length, 1);
  assert.equal(playbackErrors[0].code, 4);
  assert.equal(playbackErrors[0].pos, 343.5, "must preserve lastGoodPos when video.currentTime resets to 0");
  assert.equal(playbackErrors[0].streamRoute, "brain_online");
  assert.equal(player.active, true, "player stays held when shell returns true");
});

test("app.js outage recovery resumes after automaticGen clears, honors 10m cap Play, and drops stale health races", async () => {
  const ABI = (await import("../../web-shell/js/abi_layout.js")).default;
  const flush = () => new Promise((r) => setImmediate(r));
  let fakeNow = 1_000_000;
  function makeShell() {
    const FakeDate = function (...a) { return a.length ? new Date(...a) : new Date(fakeNow); };
    FakeDate.now = () => fakeNow;
    const timers = [];
    const context = vm.createContext({
      VELVET_ABI: ABI,
      URL,
      Date: FakeDate,
      setTimeout: (fn, ms) => { const id = timers.length + 1; timers.push({ id, fn, ms, cleared: false }); return id; },
      clearTimeout: (id) => { const t = timers.find((x) => x.id === id); if (t) t.cleared = true; },
      localStorage: { getItem: () => null },
      requestAnimationFrame: () => 1,
      document: { getElementById: () => null },
    });
    loadScript(context, "js/platform.js");
    loadScript(context, "js/brain.js");
    loadScript(context, "js/player.js");
    loadScript(context, "js/source-rollback.js");
    context.module = { exports: {} };
    const src = fs.readFileSync(path.join(SHELL_DIR, "js/app.js"), "utf8").replace(
      "module.exports = {",
      `applyFrameBlock = applySnapshots = function () {};
       module.exports = { state, handleWsEvent, diagnoseAndHandlePlaybackError, runRecoveryCheck, playOrReclaim, pauseRecoveryHold,`,
    );
    vm.runInContext(src, context);
    const api = context.module.exports;
    const brain = new context.VelvetBrain.BrainClient();
    brain.baseUrl = "http://192.168.1.50:7420";
    brain.connected = true;
    brain.setViewer("");
    const playReqs = [];
    const started = [];
    brain.getHomeRaw = async () => "{}";
    brain.resolveStreamsRaw = async () => JSON.stringify({
      auto_play: { id: "top", score: 10, cached: true },
      candidates: [{ id: "top", score: 10, cached: true }, { id: "bak", score: 8, cached: true }],
    });
    brain.playStream = async (req) => {
      playReqs.push(req);
      return { direct_url: "http://192.168.1.50:7420/stream.mkv", playback_id: "pb-" + playReqs.length, stream_route: "brain_online" };
    };
    api.state.brain = brain;
    api.state.core = { feed: () => {}, readSnapshot: () => api.state.snapshots };
    api.state.player = {
      active: true,
      yielded: false,
      playWhenReady: true,
      streamRoute: "brain_online",
      playbackId: "pb-1",
      video: { error: { code: 2 } },
      start: async (o) => { started.push(o); api.state.player.playbackId = o.playbackId; },
      stop: () => {},
      pause: () => {},
      play: () => {},
      togglePause: () => {},
      reportOutcome: () => {},
    };
    return { api, brain, playReqs, started, timers };
  }

  // 1. Full launch (clears automaticGen) -> outage -> Brain returns -> fenced recovery succeeds.
  {
    const { api, brain, playReqs, started, timers } = makeShell();
    let healthOk = false;
    brain.probeHealth = async () => {
      if (!healthOk) throw new Error("offline");
      return { url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } };
    };
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    assert.equal(playReqs.length, 1);
    assert.equal(api.state.automaticGen, null, "automaticGen cleared after initial start");

    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 343, playbackId: "pb-1", streamRoute: "brain_online" });
    await flush();
    assert.ok(api.state.recoveryHold, "entered recovery hold");
    assert.equal(api.state.recoveryHold.layer, "B");

    healthOk = true;
    const t = timers.find((x) => !x.cleared);
    assert.ok(t);
    t.fn();
    await flush();
    assert.equal(playReqs.length, 2, "recovery play sent even after automaticGen cleared");
    assert.equal(playReqs[1].expected_playback_id, "pb-1");
    assert.equal(playReqs[1].start_secs, 343);
    assert.equal(started.length, 2, "player restarted on recovered stream");
    assert.equal(api.state.recoveryHold, null, "hold cleared once playback resumed");
  }

  // 2. 10-minute cap expires hold without discarding it; pressing Play resumes via fenced /streams/play.
  {
    const { api, brain, playReqs, timers } = makeShell();
    let healthOk = false;
    brain.probeHealth = async () => {
      if (!healthOk) throw new Error("offline");
      return { url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } };
    };
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 612, playbackId: "pb-1", streamRoute: "brain_online" });
    await flush();

    // Advance past 10 minutes: timer expires the hold instead of auto-resuming.
    fakeNow += 601_000;
    const t = timers.find((x) => !x.cleared);
    t.fn();
    await flush();
    assert.ok(api.state.recoveryHold && api.state.recoveryHold.expired === true);
    assert.equal(playReqs.length, 1, "no automatic resume after 10-minute cap");

    // Viewer presses Play: resets cap and immediately runs fenced recovery.
    healthOk = true;
    api.playOrReclaim(false);
    await flush();
    assert.equal(playReqs.length, 2, "explicit Play resumed expired hold");
    assert.equal(playReqs[1].expected_playback_id, "pb-1");
    assert.equal(playReqs[1].start_secs, 612);
  }

  // 3. Starting another title while /health is in flight invalidates the old hold.
  {
    const { api, brain, playReqs } = makeShell();
    let resolveHealth;
    brain.probeHealth = () => new Promise((r) => { resolveHealth = r; });
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 120, playbackId: "pb-1", streamRoute: "brain_online" });
    // User starts movie:99 before /health answers.
    api.handleWsEvent({ type: "play_media", media_id: "movie:99" });
    await flush();
    const countAfterNewTitle = playReqs.length;
    resolveHealth({ url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } });
    await flush();
    assert.equal(playReqs.length, countAfterNewTitle, "stale /health resolution must not restart movie:7");
  }

  // 4. After recovery, a subsequent code-4 retry succeeds (lastLaunchOpts never carries stale recoveryHold).
  {
    const { api, brain, playReqs, started, timers } = makeShell();
    let healthOk = false;
    brain.probeHealth = async () => {
      if (!healthOk) throw new Error("offline");
      return { url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } };
    };
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 200, playbackId: "pb-1", streamRoute: "brain_online" });
    await flush();
    healthOk = true;
    timers.find((x) => !x.cleared).fn();
    await flush();
    assert.equal(started.length, 2);
    assert.equal(api.state.recoveryHold, null);

    // Code 4 with healthy Brain: one-shot retry must NOT be dropped by a stale recoveryHold.
    api.diagnoseAndHandlePlaybackError({ code: 4, pos: 210, playbackId: "pb-2", streamRoute: "brain_online" });
    await flush();
    assert.equal(playReqs.length, 3, "code-4 retry sent after prior recovery");
    assert.equal(started.length, 3, "player restarted on code-4 retry");
  }

  // 5. Non-transport recovery failure (502) clears hold so backup plays cleanly and Pause controls backup.
  {
    const { api, brain, started, timers } = makeShell();
    let healthOk = false;
    let failSecondPlay = true;
    let pauseCalls = 0;
    api.state.player.togglePause = () => { pauseCalls++; };
    brain.probeHealth = async () => {
      if (!healthOk) throw new Error("offline");
      return { url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } };
    };
    const origPlay = brain.playStream;
    brain.playStream = async (req) => {
      if (req.expected_playback_id && failSecondPlay) {
        failSecondPlay = false;
        const err = new Error("HTTP 502");
        err.status = 502;
        err.code = "ADDON_SOURCE_GONE";
        throw err;
      }
      return origPlay(req);
    };
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 300, playbackId: "pb-1", streamRoute: "brain_online" });
    await flush();
    healthOk = true;
    timers.find((x) => !x.cleared).fn();
    await flush();
    assert.equal(api.state.recoveryHold, null, "hold cleared when recovery falls back to backup");
    assert.equal(started.length, 2, "backup candidate started");
    api.playOrReclaim(true);
    assert.equal(pauseCalls, 1, "Play/Pause controls live backup instead of dead hold");
  }

  // 6. Wake event while recovery /streams/play is in flight does not fire a duplicate launch.
  {
    const { api, brain, playReqs, timers } = makeShell();
    let healthOk = false;
    let resolvePendingPlay;
    brain.probeHealth = async () => {
      if (!healthOk) throw new Error("offline");
      return { url: brain.baseUrl, info: { status: "ok", brain_id: "b1", wan: "online" } };
    };
    api.handleWsEvent({ type: "play_media", media_id: "movie:7" });
    await flush();
    api.diagnoseAndHandlePlaybackError({ code: 2, pos: 400, playbackId: "pb-1", streamRoute: "brain_online" });
    await flush();
    brain.playStream = (req) => {
      playReqs.push(req);
      return new Promise((r) => { resolvePendingPlay = r; });
    };
    healthOk = true;
    timers.find((x) => !x.cleared).fn();
    await flush();
    assert.equal(playReqs.length, 2);
    // Concurrent wake event during in-flight /streams/play must be ignored.
    api.runRecoveryCheck(api.state.recoveryHold);
    await flush();
    assert.equal(playReqs.length, 2, "single-flight resuming flag prevented duplicate playStream");
    resolvePendingPlay({ direct_url: "http://192.168.1.50:7420/stream.mkv", playback_id: "pb-2", stream_route: "brain_online" });
    await flush();
  }
});
