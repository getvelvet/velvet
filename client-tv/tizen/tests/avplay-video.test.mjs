import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import { Clock, VIDEO, audio, facade, read } from "./harness.mjs";

const names = t => t.avplay.calls.map(c => c[0]);
const clean = t => assert.deepEqual(t.avplay.violations, []);

test("a source opens in Samsung's order, starts at its bookmark, and proves itself by a running clock", () => {
  const t = facade();
  t.start();
  assert.equal(t.video.paused, false, "wanted from the first moment, so a hung prepare counts as a stall");
  // What player.start() does to resume.
  t.video.addEventListener("loadedmetadata", () => { t.video.currentTime = 750; });
  t.clock.run(400);
  assert.deepEqual(names(t), ["open", "setListener", "setDisplayRect", "setDisplayMethod", "setSilentSubtitle", "prepareAsync", "getDuration", "seekTo"]);
  assert.deepEqual(t.avplay.calls[2], ["setDisplayRect", 0, 0, 1920, 1080]);
  assert.equal(t.video.currentTime, 750, "already its place while still seeking");
  assert.equal(t.video.videoWidth, 0);
  t.clock.run(400);
  assert.equal(names(t).at(-1), "play", "only after the seek settled");
  assert.ok(!t.events.includes("playing"), "play() alone shows nothing");
  t.clock.run(600);
  assert.deepEqual(t.events, ["play", "loadedmetadata", "seeked", "playing"]);
  assert.deepEqual([t.video.videoWidth, t.video.videoHeight, t.video.readyState, t.video.duration], [3840, 1600, 4, 7200]);
  assert.ok(Math.abs(t.video.currentTime - 750.5) < 0.3);
  clean(t);
});

test("relative seeks add up while one is in flight, and only the last target is sent", () => {
  const t = facade();
  t.start();
  t.clock.run(2000);
  t.video.currentTime = 100;
  for (let i = 0; i < 5; i++) t.video.currentTime += 15;
  assert.equal(t.video.currentTime, 175);
  assert.equal(t.video.seeking, true);
  t.clock.run(900);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "seekTo").map(c => c[1]), [100_000, 175_000]);
  assert.equal(t.video.seeking, false);
  assert.equal(t.events.filter(e => e === "seeked").length, 1);
  t.video.currentTime = 0;
  t.clock.run(500);
  t.video.currentTime = 7200;
  t.clock.run(500);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "seekTo").slice(2).map(c => c[1]), [1000, 7_199_000], "never the very start or end");
  clean(t);
});

test("pause before prepare settles is honoured; play then starts it", () => {
  const t = facade();
  t.start();
  t.video.pause();
  t.clock.run(5000);
  assert.equal(t.avplay.state, "READY");
  assert.ok(!names(t).includes("play"));
  t.video.play();
  t.clock.run(1000);
  assert.equal(t.avplay.state, "PLAYING");
  t.video.pause();
  assert.equal(t.avplay.state, "PAUSED");
  clean(t);
});

test("teardown waits for a pending operation, a hung one is closed after 3 s, and the next source follows", () => {
  const t = facade();
  t.start("http://a/1");
  t.start("http://a/2");
  assert.equal(names(t).filter(n => n === "open").length, 1, "nothing else while the first prepares");
  t.clock.run(1500);
  assert.equal(t.avplay.url, "http://a/2");
  assert.equal(t.avplay.state, "PLAYING");
  assert.equal(t.avplay.forcedCloses, 0);

  t.avplay.media.prepare = "hang";
  t.start("http://a/3");
  t.video.removeAttribute("src");
  t.video.load();
  t.clock.run(2900);
  assert.equal(t.avplay.url, "http://a/3");
  t.clock.run(200);
  assert.equal(t.avplay.state, "NONE", "the decoder is free");
  assert.equal(t.avplay.forcedCloses, 1);
  clean(t);
});

test("an open or a restore that never answers ends as a network error, not as an endless wait", () => {
  const t = facade({ prepare: "hang" });
  t.start();
  t.clock.run(44_000);
  assert.equal(t.video.error, null);
  t.clock.run(2000);
  assert.equal(t.video.error.code, 2);
  const u = facade({ restore: "hang" });
  u.start();
  u.clock.run(3000);
  u.hide(true);
  u.hide(false);
  u.clock.run(46_000);
  assert.equal(u.video.error.code, 2);
  clean(t);
  clean(u);
});

test("emptying the element releases AVPlay and forgets the source", () => {
  const t = facade();
  t.start();
  t.clock.run(2000);
  t.video.pause();
  t.video.removeAttribute("src");
  t.video.load();
  assert.equal(t.avplay.state, "NONE");
  assert.deepEqual([t.video.src, t.video.currentTime, t.video.videoWidth, t.video.readyState, t.video.error], ["", 0, 0, 0, null]);
  const heard = t.events.length;
  t.clock.run(5000);
  assert.equal(t.events.length, heard, "nothing of it arrives later");
  clean(t);
});

test("each way to fail arrives once, as an event, after start() has returned", () => {
  for (const [media, code] of [
    [{ open: "throw" }, 4],
    [{ prepare: "throw" }, 2],
    [{ prepare: "fail" }, 2],
    [{ prepare: "fail", error: "PLAYER_ERROR_NOT_SUPPORTED_FILE" }, 4],
    [{ prepare: "fail", error: "PLAYER_ERROR_NO_SUCH_FILE" }, 2],
    [{ prepare: "fail", error: "" }, 4],
  ]) {
    const t = facade(media);
    let heard = null;
    t.video.addEventListener("error", () => { heard = t.video.error.code; });
    t.start();
    assert.equal(heard, null, JSON.stringify(media));
    t.clock.run(3000);
    assert.equal(heard, code, JSON.stringify(media));
    assert.equal(t.events.filter(e => e === "error").length, 1);
    assert.equal(t.avplay.state, "NONE", "the decoder is freed");
    clean(t);
  }
});

test("errors while playing keep the place and say whether it was the network or the file", () => {
  for (const [type, code] of [["PLAYER_ERROR_CONNECTION_FAILED", 2], ["PLAYER_ERROR_NOT_SUPPORTED_FORMAT", 3], ["PLAYER_ERROR_GENEREIC", 4]]) {
    const t = facade();
    t.start();
    t.clock.run(3000);
    const { listener } = t.avplay;
    listener.onerror("PLAYER_ERROR_SEEK_FAILED");
    listener.onerror(type);
    listener.onerror(type);
    t.clock.run(1000);
    assert.equal(t.video.error.code, code);
    assert.equal(t.events.filter(e => e === "error").length, 1);
    assert.ok(t.video.currentTime > 1.5);
    clean(t);
  }
});

test("a failed seek during playback goes on from where it is; one that never answers is given up", () => {
  for (const seek of ["fail", "hang", "throw"]) {
    const t = facade();
    t.start();
    t.clock.run(3000);
    t.avplay.media.seek = seek;
    t.video.currentTime = 500;
    t.clock.run(seek === "hang" ? 15_500 : 900);
    assert.equal(t.video.seeking, false, seek);
    assert.ok(t.video.currentTime < 20, seek);
    assert.equal(t.video.error, null);
    clean(t);
  }
});

test("resuming never starts over: a refused seek is retried once in playback, then the source fails", () => {
  const t = facade({ seek: "fail" });
  t.video.addEventListener("loadedmetadata", () => { t.video.currentTime = 750; });
  t.start();
  t.clock.run(900);
  assert.equal(t.video.currentTime, 750, "progress reports keep the bookmark");
  t.avplay.media.seek = "ok";
  t.clock.run(1200);
  assert.ok(t.events.includes("playing"));
  assert.ok(t.video.currentTime >= 750);

  const u = facade({ seek: "fail" });
  u.video.addEventListener("loadedmetadata", () => { u.video.currentTime = 750; });
  u.start();
  u.clock.run(4000);
  assert.equal(u.video.error.code, 4);
  assert.equal(u.video.currentTime, 750);
  clean(t);
  clean(u);
});

test("sound guard: fails only when there is sound and none of it can be decoded", () => {
  const cases = [
    ["DTS only", [VIDEO, audio(1, "eng", "DTS")], 1, 3],
    ["TrueHD and DTS-HD", [VIDEO, audio(1, "eng", "TRUEHD"), audio(2, "eng", "dtsh")], 1, 3],
    ["video only", [VIDEO], null, null],
    ["no metadata at all", [], null, null],
    ["unreadable metadata", [VIDEO, { index: 1, type: "AUDIO", extra_info: "{oops" }], 1, null],
    ["metadata without a codec", [VIDEO, { index: 1, type: "AUDIO", extra_info: null }], 1, null],
    ["Dolby", [VIDEO, audio(1, "eng", "EAC3")], 1, null],
  ];
  for (const [name, tracks, current, code] of cases) {
    const t = facade({ tracks, current });
    t.start();
    t.clock.run(4000);
    assert.equal(t.video.error?.code ?? null, code, name);
    assert.equal(t.events.includes("playing"), code === null, name + ": never called playing before the check");
    assert.equal(t.video.readyState >= 2, code === null, name);
    assert.equal(t.video.videoWidth > 0, code === null, name);
    clean(t);
  }
});

test("a silent default track gives way to one that can be heard before playback counts", () => {
  const t = facade({ tracks: [VIDEO, audio(4, "eng", "TrueHD"), audio(7, "eng", "AC-3")], current: 4 });
  t.start();
  t.clock.run(2000);
  assert.deepEqual(t.avplay.calls.filter(c => c[0] === "setSelectTrack"), [["setSelectTrack", "AUDIO", 7]]);
  assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, true]);
  t.video.audioTracks[0].enabled = true;
  assert.equal(t.video.audioTracks[0].enabled, false, "and the silent one cannot be picked");
  clean(t);
});

test("audio tracks: by position for the shell, by raw index for AVPlay, and only while playing", () => {
  const t = facade({ tracks: [audio(3, "eng"), VIDEO, audio(9, "jpn")], current: 3 });
  t.start();
  assert.equal(t.video.audioTracks.length, 0);
  t.clock.run(2000);
  assert.deepEqual([...t.video.audioTracks].map(a => a.language), ["eng", "jpn"]);
  t.video.pause();
  t.video.audioTracks[1].enabled = true;
  assert.equal(t.video.audioTracks[1].enabled, true);
  assert.equal(t.avplay.selected, 3, "not while paused");
  t.video.play();
  assert.equal(t.avplay.selected, 9);

  t.avplay.media.select = "throw";
  t.video.audioTracks[0].enabled = true;
  assert.deepEqual([...t.video.audioTracks].map(a => a.enabled), [false, true], "a refused pick is not shown as made");
  clean(t);
});

test("Fill asks for a crop and falls back to letterbox, never to a stretch", () => {
  for (const cropped of [true, false]) {
    const t = facade({ cropped });
    t.start();
    t.clock.run(1000);
    t.video.style.objectFit = "cover";
    assert.equal(t.avplay.displayMethod, cropped ? "PLAYER_DISPLAY_MODE_CROPPED_FULL" : "PLAYER_DISPLAY_MODE_LETTER_BOX");
    t.video.style.objectFit = "contain";
    assert.equal(t.avplay.displayMethod, "PLAYER_DISPLAY_MODE_LETTER_BOX");
    clean(t);
  }
});

test("buffering and the end reach the page; the end frees the decoder and can be left again", () => {
  const t = facade({ durationMs: 60_000 });
  t.start();
  t.clock.run(2000);
  t.avplay.listener.onbufferingstart();
  t.avplay.listener.onbufferingcomplete();
  t.clock.run(60_000);
  assert.deepEqual(t.events.slice(-4), ["waiting", "canplay", "pause", "ended"]);
  assert.deepEqual([t.video.ended, t.video.currentTime, t.video.paused, t.avplay.state], [true, 60, true, "NONE"]);
  t.avplay.media.stalled = false;
  t.video.currentTime = 30;
  t.video.play();
  t.clock.run(3000);
  assert.equal(t.avplay.state, "PLAYING");
  assert.ok(t.video.currentTime > 30 && t.video.currentTime < 33);
  clean(t);
});

test("Home: suspended from playback, restored paused at the same place, silent throughout", () => {
  for (const restoresTo of ["PLAYING", "PAUSED"]) {
    const t = facade({ restoresTo });
    t.start();
    t.clock.run(5000);
    t.video.audioTracks[1].enabled = true;
    const at = t.video.currentTime;
    // The shell pauses first, then tells the platform.
    t.doc.hidden = true;
    t.video.pause();
    t.video.visibilityChanged();
    assert.equal(t.avplay.suspendedFrom, "PAUSED");
    t.clock.run(60_000);
    t.hide(false);
    t.clock.run(2000);
    assert.deepEqual(t.avplay.calls.find(c => c[0] === "restoreAsync").slice(1), ["http://192.168.1.50:7420/a.mkv", Math.round(at * 1000), false]);
    assert.equal(t.avplay.state, "PAUSED", "whatever the TV restored it to");
    assert.equal(t.video.currentTime, at);
    t.video.play();
    t.clock.run(1000);
    assert.equal(t.avplay.state, "PLAYING");
    assert.equal(t.avplay.selected, 2, "with the chosen language");
    clean(t);
  }
});

test("Home before the first frame: nothing to suspend, so it closes and opens again on return", () => {
  for (const after of [0, 200, 400]) {
    const t = facade();
    t.start();
    t.video.addEventListener("loadedmetadata", () => { if (!t.video.seeking) t.video.currentTime = 750; });
    t.clock.run(after);
    t.doc.hidden = true;
    t.video.pause();
    t.video.visibilityChanged();
    t.clock.run(10_000);
    assert.equal(t.avplay.state, "NONE", `after ${after} ms`);
    assert.ok(!names(t).includes("suspend"));
    t.hide(false);
    t.clock.run(3000);
    assert.equal(t.avplay.state, "READY");
    t.video.play();
    t.clock.run(2000);
    assert.equal(t.avplay.state, "PLAYING");
    clean(t);
  }
  const t = facade();
  t.doc.hidden = true;
  t.start();
  t.clock.run(5000);
  assert.deepEqual(names(t), [], "a source that arrives behind another app waits");
  t.hide(false);
  assert.equal(names(t)[0], "open");
});

test("Home with nothing open touches nothing, and a dead link on return is a network error", () => {
  const t = facade();
  t.hide(true);
  t.hide(false);
  assert.deepEqual(names(t), []);
  t.start();
  t.clock.run(3000);
  t.hide(true);
  t.avplay.media.restore = "fail";
  t.hide(false);
  t.clock.run(1000);
  assert.equal(t.video.error.code, 2);
  assert.ok(t.video.currentTime > 1.5, "with its place");
  clean(t);
});

// ---------------- The same script on a plain <video> ----------------

/** HTMLVideoElement's behaviour for the parts the player uses, on the same clock and timings. */
function plainVideo(clock, { durationMs = 7_200_000, opMs = 400 } = {}) {
  const listeners = {};
  let gen = 0, pos = 0, target = null, ready = false, shown = false, at = clock.now;
  const later = (fn, ms = 0) => { const g = gen; clock.globals.setTimeout(() => { if (g === gen) fn(); }, ms); };
  const fire = name => (listeners[name] ?? []).slice().forEach(fn => fn({ type: name }));
  const emit = name => later(() => fire(name));
  const moving = () => ready && !v.paused && target === null && !v.ended;
  const catchUp = () => { if (moving()) pos += (clock.now - at) / 1000; at = clock.now; };
  const v = {
    style: {}, buffered: { length: 0 }, audioTracks: undefined, src: "", error: null,
    paused: true, ended: false, seeking: false, readyState: 0, videoWidth: 0, videoHeight: 0, duration: NaN,
    addEventListener: (name, fn) => { (listeners[name] ??= []).push(fn); },
    removeEventListener: (name, fn) => { listeners[name] = (listeners[name] ?? []).filter(f => f !== fn); },
    removeAttribute() { this.src = ""; },
    load() {
      gen += 1; catchUp();
      Object.assign(this, { paused: true, ended: false, seeking: false, readyState: 0, videoWidth: 0, videoHeight: 0, duration: NaN, error: null });
      pos = 0; target = null; ready = shown = false;
      if (this.src) later(() => { ready = true; at = clock.now; v.duration = durationMs / 1000; v.readyState = 1; fire("loadedmetadata"); }, opMs);
    },
    play() { if (this.paused) { catchUp(); this.paused = false; emit("play"); } return Promise.resolve(); },
    pause() { if (!this.paused) { catchUp(); this.paused = true; emit("pause"); } },
    get currentTime() { catchUp(); return target ?? pos; },
    set currentTime(secs) {
      catchUp(); target = secs; v.seeking = true;
      later(() => { if (target !== secs) return; pos = secs; target = null; at = clock.now; v.seeking = false; fire("seeked"); }, opMs);
    },
  };
  clock.globals.setInterval(() => {
    catchUp();
    if (!moving()) return;
    if (!shown) { shown = true; Object.assign(v, { readyState: 4, videoWidth: 3840, videoHeight: 1600 }); fire("playing"); }
    if (pos * 1000 >= durationMs) { pos = durationMs / 1000; v.ended = v.paused = true; fire("pause"); fire("ended"); return; }
    fire("timeupdate");
  }, 250);
  return { video: v, fail(code) { v.error = { code }; fire("error"); } };
}

test("the shared player behaves the same on AVPlay as on a plain <video>", () => {
  function play(kind) {
    const clock = new Clock();
    let video, fail;
    if (kind === "avplay") {
      const t = facade({ durationMs: 900_000 });
      Object.assign(clock, t.clock);
      clock.steps = t.clock.steps.bind(t.clock);
      video = t.video;
      fail = () => t.avplay.listener.onerror("PLAYER_ERROR_CONNECTION_FAILED");
      t.clock.view = clock;
      return drive(t.clock, video, fail, () => assert.deepEqual(t.avplay.violations, []));
    }
    const plain = plainVideo(clock, { durationMs: 900_000 });
    return drive(clock, plain.video, () => plain.fail(2), () => {});
  }
  function drive(clock, video, fail, check) {
    const log = [];
    const near = secs => Math.round(secs / 2) * 2;
    const FakeDate = class extends Date { constructor() { super(clock.now); } static now() { return clock.now; } };
    const context = vm.createContext({ ...clock.globals, Date: FakeDate, VelvetBrain: { isSafeHttpUrl: () => true }, localStorage: { getItem: () => null, setItem() {} } });
    vm.runInContext(read("web-shell/js/player.js"), context);
    const player = new context.VelvetStarfishPlayer({
      video,
      brain: {
        viewer: { id: "household" }, getDirectTracks: () => new Promise(() => {}),
        postProgress: body => { log.push(["progress", near(body.position_secs), body.playback_stopped]); },
        postPlaybackOutcome: body => { log.push(["outcome", body.result]); },
        releaseStream: lease => { log.push(["release", lease]); },
      },
      onStateChange: st => { log.push(["state", JSON.stringify(st)]); },
      onPlaybackError: info => { log.push(["error", info.code, near(info.pos)]); return true; },
      onEnded: () => { log.push(["ended"]); return true; },
    });
    const sample = label => log.push([label, player.playWhenReady, player.buffering, near(player.position()), video.paused, video.ended,
      video.seeking, video.readyState >= 2, video.videoWidth > 0]);
    const start = (id, startSecs) => player.start({ url: "http://192.168.1.50/" + id, playbackId: id, leaseId: "lease-" + id, streamId: id, mediaId: "movie:7", startSecs });
    start("one", 300);
    sample("starting");
    clock.run(3000); sample("playing");
    player.pause(); clock.run(1000); sample("paused");
    player.togglePause(); clock.run(1000); sample("again");
    player.seekTo(video.currentTime + 60); player.seekTo(video.currentTime + 60); sample("seeking");
    clock.run(3000); sample("sought");
    clock.run(100_000); sample("later");
    player.holdStalled(); sample("held");
    clock.run(5000); sample("still held");
    start("two", 500); clock.run(3000); sample("two");
    fail(); clock.run(100); log.push(["code", video.error.code]);
    player.detachForRevert(); clock.run(1000); sample("detached");
    start("three", 890); clock.run(20_000); sample("over");
    player.stop(true); clock.run(1000); sample("stopped");
    check();
    return log;
  }
  assert.deepEqual(play("avplay"), play("plain"));
});

// ---------------- Seeded interleavings ----------------

test("any interleaving of actions, faults and late answers keeps Samsung's rules and settles where asked", () => {
  const seeds = Number(process.env.TIZEN_EXPLORER_SEEDS || 600);
  let forced = 0, failures = 0, ended = 0, restored = 0;
  for (let seed = 1; seed <= seeds; seed++) {
    let s = seed;
    const random = () => { s = (s + 0x6d2b79f5) | 0; let x = Math.imul(s ^ (s >>> 15), 1 | s); x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x; return ((x ^ (x >>> 14)) >>> 0) / 4294967296; };
    const pick = list => list[Math.floor(random() * list.length)];
    const t = facade({ durationMs: pick([20_000, 7_200_000]) });
    const { video, avplay, clock } = t;
    const trail = [];
    let url = "", n = 0, errors = 0;
    video.addEventListener("error", () => { errors += 1; });
    video.addEventListener("playing", () => { assert.equal(avplay.url, url, "an event of an earlier source"); });
    const actions = {
      load() { url = "http://a/" + ++n; errors = 0; avplay.media.stalled = false; t.start(url); },
      loadPaused() { actions.load(); video.pause(); },
      empty() { url = ""; errors = 0; video.pause(); video.removeAttribute("src"); video.load(); },
      play: () => video.play(),
      pause: () => video.pause(),
      seek() { avplay.media.stalled = false; video.currentTime = random() * 25; },
      nudge() { avplay.media.stalled = false; video.currentTime += 10; },
      hide() { t.doc.hidden = true; video.pause(); video.visibilityChanged(); },
      hideOnly: () => t.hide(true),
      show: () => t.hide(false),
      track() { const list = video.audioTracks; if (list.length) list[Math.floor(random() * list.length)].enabled = true; },
      fit() { video.style.objectFit = pick(["cover", "contain"]); },
      buffer() { avplay.listener.onbufferingstart?.(); },
      nativeError() { avplay.listener.onerror?.(pick(["PLAYER_ERROR_CONNECTION_FAILED", "PLAYER_ERROR_INVALID_OPERATION", "PLAYER_ERROR_SEEK_FAILED"])); },
      faults() { for (const op of ["prepare", "seek", "restore"]) avplay.media[op] = pick(["ok", "ok", "fail", "hang", "throw"]); },
      heal() { Object.assign(avplay.media, { prepare: "ok", seek: "ok", restore: "ok" }); },
      slow() { avplay.media.opMs = pick([0, 50, 400, 2500]); },
      codecs() { avplay.media.tracks = pick([[VIDEO, audio(1, "eng"), audio(2, "jpn")], [VIDEO, audio(1, "eng", "DTS"), audio(2, "jpn")], [VIDEO]]); },
    };
    try {
      for (let i = 0; i < 40; i++) {
        const name = pick(Object.keys(actions));
        trail.push(name);
        actions[name]();
        assert.ok(errors <= 1, "one error per source");
        clock.run(pick([0, 0, 10, 300, 1200, 4000]));
      }
      actions.heal();
      avplay.media.opMs = 100;
      avplay.media.stalled = true;
      t.hide(false);
      clock.run(50_000);
      assert.deepEqual(avplay.violations, []);
      if (!url || video.error || video.ended) {
        assert.equal(avplay.state, "NONE", "nothing wanted, nothing open");
      } else {
        assert.equal(avplay.url, url);
        assert.equal(avplay.state === "PLAYING", !video.paused, `${avplay.state}, paused ${video.paused}`);
        assert.equal(avplay.suspendedFrom, null);
        assert.equal(video.seeking && !video.paused, false, "no seek left hanging");
      }
      video.destroy();
      if (!avplay.pending) assert.equal(avplay.state, "NONE");
    } catch (err) {
      err.message = `seed ${seed} [${trail.join(" ")}]: ${err.message}`;
      throw err;
    }
    forced += avplay.forcedCloses;
    failures += video.error || errors ? 1 : 0;
    ended += t.events.includes("ended") ? 1 : 0;
    restored += avplay.calls.some(c => c[0] === "restoreAsync") ? 1 : 0;
  }
  // The walk has to have been somewhere for its silence to mean anything.
  assert.ok(forced > 0 && failures > 0 && ended > 0 && restored > 0, JSON.stringify({ forced, failures, ended, restored }));
});
