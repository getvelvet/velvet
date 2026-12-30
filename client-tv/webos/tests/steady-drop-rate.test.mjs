import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import { es5Violations } from "../../web-shell/tests/es5.mjs";

const playerSource = fs.readFileSync(new URL("../../web-shell/js/player.js", import.meta.url), "utf8");

function createHarness(opts = {}) {
  let nowMs = opts.startNowMs ?? 1_000_000;
  let droppedFrames = 0;
  const listeners = Object.create(null);
  const outcomes = [];

  const video = {
    style: {},
    currentTime: 0,
    duration: opts.duration ?? 3600,
    paused: false,
    seeking: false,
    ended: false,
    error: null,
    videoWidth: 1920,
    videoHeight: 1080,
    buffered: { length: 0 },
    addEventListener(name, fn) {
      listeners[name] = listeners[name] || [];
      listeners[name].push(fn);
    },
    removeEventListener(name, fn) {
      listeners[name] = (listeners[name] || []).filter((f) => f !== fn);
    },
    load() {},
    play() {
      this.paused = false;
      return Promise.resolve();
    },
    pause() {
      this.paused = true;
    },
    removeAttribute() {},
  };

  if (opts.withQuality !== false) {
    video.getVideoPlaybackQuality = () => ({ droppedVideoFrames: droppedFrames });
  }

  const FakeDate = function (...args) {
    return args.length ? new Date(...args) : new Date(nowMs);
  };
  FakeDate.now = () => nowMs;

  const ctx = vm.createContext({
    console,
    Date: FakeDate,
    setTimeout,
    clearTimeout,
    setInterval: () => 1,
    clearInterval: () => {},
    VelvetBrain: { isSafeHttpUrl: () => true },
  });
  ctx.window = ctx;
  vm.runInContext(playerSource, ctx, { filename: "client-tv/web-shell/js/player.js" });

  const player = new ctx.VelvetStarfishPlayer({
    video,
    brain: {
      viewer: { id: "household" },
      postPlaybackOutcome: (body) => outcomes.push(body),
      postProgress: () => Promise.resolve(null),
      getDirectTracks: () => Promise.resolve(null),
      releaseStream: () => {},
    },
    now: () => nowMs,
  });

  function emit(name) {
    for (const fn of (listeners[name] || []).slice()) fn();
  }

  function advance(seconds, addDrops = 0) {
    const steps = Math.max(1, Math.round(seconds));
    const stepSecs = seconds / steps;
    const dropsPerStep = addDrops / steps;
    let accum = 0;
    for (let i = 0; i < steps; i++) {
      nowMs += Math.round(stepSecs * 1000);
      video.currentTime += stepSecs;
      accum += dropsPerStep;
      const whole = Math.floor(accum);
      if (whole > 0) {
        droppedFrames += whole;
        accum -= whole;
      }
      emit("timeupdate");
    }
    if (accum > 0.0001) {
      droppedFrames += Math.round(accum);
    }
  }

  return {
    player,
    video,
    outcomes,
    emit,
    advance,
    addDrops(n) {
      droppedFrames += n;
    },
    setDrops(n) {
      droppedFrames = n;
    },
    advanceClockMs(ms) {
      nowMs += ms;
    },
  };
}

test("web-shell player.js remains strict ES5", () => {
  assert.deepEqual(es5Violations(playerSource), []);
});

test("StarfishPlayer emits steady-state drops_per_min on ok outcome and ignores startup drops", async () => {
  const h = createHarness({ duration: 3600 });
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/movie.mkv",
    playbackId: "pb-steady",
    streamId: "s-1",
    mediaId: "movie:100",
    title: "Steady Film",
    startSecs: 0,
  });

  h.emit("playing");
  // 5s startup grace: 40 dropped frames must be ignored.
  h.advance(5, 40);
  // 85s steady-state playback with 60 drops => 60 * 60 / 85 = 42.35 drops/min.
  h.advance(85, 60);

  assert.equal(h.outcomes.length, 1);
  assert.equal(h.outcomes[0].result, "ok");
  assert.equal(h.outcomes[0].drops_per_min, 42.35);
  assert.equal(h.player.getTelemetry().dropped_frames, 100);
});

test("StarfishPlayer excludes seek, post-seek settle, pause, buffering, and resize drops while reporting 0 for clean playback", async () => {
  const h = createHarness({ duration: 3600 });
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/movie.mkv",
    playbackId: "pb-seeks",
    streamId: "s-2",
    mediaId: "movie:101",
    title: "Seek Heavy Film",
    startSecs: 0,
  });

  h.emit("playing");
  // Startup drops: 20
  h.advance(5, 20);
  // 25s clean steady playback
  h.advance(25, 0);

  // Seek #1 with 40 drops during seek + 30 drops during 5s post-seek settle.
  h.video.seeking = true;
  h.emit("seeking");
  h.addDrops(40);
  h.advanceClockMs(2000);
  h.video.currentTime = 300;
  h.video.seeking = false;
  h.emit("seeked");
  h.advance(5, 30);

  // Pause & buffering burst with 25 drops + 5s resume settle.
  h.video.paused = true;
  h.emit("pause");
  h.addDrops(15);
  h.advanceClockMs(3000);
  h.video.paused = false;
  h.emit("waiting");
  h.addDrops(10);
  h.advanceClockMs(1500);
  h.emit("playing");
  h.advance(5, 11);

  // Mid-stream resolution switch (`resize`) with 10 drops during settle.
  h.video.videoWidth = 3840;
  h.video.videoHeight = 2160;
  h.emit("resize");
  h.advance(5, 10);

  // Remaining 50s clean steady playback (total watched >= 90s, steady >= 70s, 0 steady drops).
  h.advance(50, 0);

  assert.equal(h.outcomes.length, 1);
  assert.equal(h.outcomes[0].result, "ok");
  assert.equal(h.outcomes[0].drops_per_min, 0);
  // Cumulative telemetry still reflects all 136 drops.
  assert.equal(h.player.getTelemetry().dropped_frames, 136);
});

test("StarfishPlayer omits drops_per_min below the 30s steady-state sample floor on short clips", async () => {
  // 30s clip hits ok outcome at 15s watched => only 10s steady playback (< 30s floor).
  const h = createHarness({ duration: 30 });
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/clip.mkv",
    playbackId: "pb-short",
    streamId: "s-3",
    mediaId: "movie:102",
    title: "Short Clip",
    startSecs: 0,
  });

  h.emit("playing");
  h.advance(5, 5);
  h.advance(10, 12);

  assert.equal(h.outcomes.length, 1);
  assert.equal(h.outcomes[0].result, "ok");
  assert.equal("drops_per_min" in h.outcomes[0], false);
});

test("StarfishPlayer omits drops_per_min when getVideoPlaybackQuality is absent (e.g. Tizen AVPlay)", async () => {
  const h = createHarness({ duration: 3600, withQuality: false });
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/tizen.mkv",
    playbackId: "pb-avplay",
    streamId: "s-4",
    mediaId: "movie:103",
    title: "Tizen Film",
    startSecs: 0,
  });

  h.emit("playing");
  h.advance(95, 0);

  assert.equal(h.outcomes.length, 1);
  assert.equal(h.outcomes[0].result, "ok");
  assert.equal("drops_per_min" in h.outcomes[0], false);
});

test("StarfishPlayer never sends drops_per_min on failure outcomes and resets cleanly on new session", async () => {
  const h = createHarness({ duration: 3600 });
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/fail.mkv",
    playbackId: "pb-fail",
    streamId: "s-5",
    mediaId: "movie:104",
    title: "Failing Film",
    startSecs: 0,
  });

  h.emit("playing");
  h.advance(5, 0);
  h.advance(45, 90); // 120 drops/min in steady state, but below 90s ok threshold.
  h.player.reportOutcome("decoder_error");

  assert.equal(h.outcomes.length, 1);
  assert.equal(h.outcomes[0].result, "decoder_error");
  assert.equal("drops_per_min" in h.outcomes[0], false);

  // Starting a fresh session resets steady state completely.
  h.video.currentTime = 0;
  h.setDrops(0);
  await h.player.start({
    url: "http://192.168.1.10:7420/stream/clean.mkv",
    playbackId: "pb-clean",
    streamId: "s-6",
    mediaId: "movie:105",
    title: "Clean Film",
    startSecs: 0,
  });
  h.emit("playing");
  h.advance(5, 25);
  h.advance(85, 0);

  assert.equal(h.outcomes.length, 2);
  assert.equal(h.outcomes[1].result, "ok");
  assert.equal(h.outcomes[1].drops_per_min, 0);
});
