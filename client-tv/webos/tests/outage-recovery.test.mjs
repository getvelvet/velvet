import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";

const WEBOS_DIR = path.resolve(import.meta.dirname, "..");

function loadScript(ctx, rel) {
  const full = path.join(WEBOS_DIR, rel);
  vm.runInContext(fs.readFileSync(full, "utf8"), ctx, { filename: full });
}

test("luna.js splits lanUp from internetUp so ISP outages do not mark LAN offline", () => {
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
  loadScript(ctx, "js/luna.js");

  const events = [];
  ctx.VelvetLuna.subscribeNetwork((ev) => events.push(ev));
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
      postOutcome: (body) => outcomes.push(body),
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
