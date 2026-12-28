// Going back to the previous source when a manual switch fails: the shared contract traces, then
// the real shell and player over a scripted <video>, Brain and clock.
// Needs no Wasm core: run with `node --test client-tv/webos/tests/source-rollback.test.mjs`.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import { createRequire } from "node:module";
import ABI from "../../web-shell/js/abi_layout.js";

const require = createRequire(import.meta.url);
const SourceRollback = require("../../web-shell/js/source-rollback.js");
const read = file => fs.readFileSync(new URL(file, import.meta.url), "utf8");
const contract = JSON.parse(read("../../../testdata/contract/source_rollback.json"));

test("contract: constants, notices, source identity, saved candidate and arming", () => {
  assert.equal(SourceRollback.TICK_MS, contract.timing.tick_ms);
  assert.equal(SourceRollback.PROVE_MS, contract.timing.prove_ms);
  assert.equal(SourceRollback.STALL_MS, contract.timing.stall_ms);
  assert.equal(SourceRollback.MAX_GAP_MS, contract.timing.max_gap_ms);
  assert.deepEqual(SourceRollback.NOTICES, contract.copy);
  for (const { name, a, b, same } of contract.same_source) {
    assert.equal(SourceRollback.sameSource(a, b), same, name);
    assert.equal(SourceRollback.sameSource(b, a), same, name + " (swapped)");
  }
  const { candidate, saved } = contract.saved_candidate;
  const before = JSON.stringify(candidate);
  assert.deepEqual(SourceRollback.savedCandidate(candidate), saved);
  assert.equal(JSON.stringify(candidate), before, "the list's own candidate is untouched");
  for (const c of contract.arming) {
    assert.equal(SourceRollback.canArm(c.rendered, c.replayable, c.same_unit, c.same_source), c.armed, c.name);
  }
});

for (const trace of contract.traces) {
  test("contract trace: " + trace.name, () => {
    const machine = new SourceRollback();
    let now = 1000, pos = 0;
    trace.steps.forEach((step, i) => {
      let effect = "none";
      switch (step.event) {
        case "arm": machine.arm({}, !!trace.saved_local, now); break;
        case "ticks":
          for (let n = 0; n < step.count; n++) {
            assert.equal(effect, "none", `step ${i} acted early`);
            now += step.gap_ms ?? contract.timing.tick_ms;
            pos += step.advance ?? 0;
            effect = machine.tick(now, pos, !!step.frame, step.playing !== false);
          }
          break;
        case "suspend": machine.suspend(); break;
        case "resume": machine.resume(now); break;
        case "outage": effect = machine.outage(step.no_internet); break;
        case "fail": effect = machine.fail(step.reason); break;
        case "restarting": machine.restarting(); break;
        case "cancel": machine.cancel(); break;
        default: assert.fail("unknown event " + step.event);
      }
      assert.equal(effect, step.effect ?? "none", `step ${i} (${step.event}) effect`);
      assert.equal(machine.state, step.state, `step ${i} (${step.event}) state`);
      if (step.reason_after) assert.equal(machine.reason, step.reason_after, `step ${i} reason`);
    });
  });
}

const flush = async () => { for (let i = 0; i < 5; i++) await new Promise(r => setImmediate(r)); };
const HASH = n => String(n).repeat(40);
const A = { id: "torz:a", info_hash: HASH("a"), file_idx: 0, provider: "torbox", cached: true, score: 9 };
const B = { id: "torz:b", info_hash: HASH("b"), file_idx: 0, provider: "torbox", cached: true, score: 5 };
const C = { id: "torz:c", info_hash: HASH("c"), file_idx: 0, provider: "torbox", cached: true, score: 4 };
const MOVIE = "movie:7";
const { copy } = contract;
const fence = r => [r.expected_playback_id, r.strict_expected_playback_id, r.switch_seq];

/** The shipped shell and player, a scripted video element, Brain and clock. */
function shell({ viewer = "" } = {}) {
  let now = 1_000_000, seq = 0;
  const timers = new Map();
  const listeners = {}, docListeners = {}, elements = {};
  const FakeDate = class extends Date {
    constructor(...a) { super(...(a.length ? a : [now])); }
    static now() { return now; }
  };
  const element = () => ({
    hidden: true, textContent: "", style: {}, dataset: {}, value: "",
    addEventListener() {}, setAttribute() {}, removeAttribute() {}, appendChild() {}, focus() {}, blur() {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
  });
  const context = vm.createContext({
    VELVET_ABI: ABI, URL, Date: FakeDate, AbortController, console,
    window: { addEventListener() {} },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    requestAnimationFrame: () => 1,
    setTimeout(fn, ms) { timers.set(++seq, { fn, at: now + ms }); return seq; },
    clearTimeout(id) { timers.delete(id); },
    setInterval(fn, ms) { timers.set(++seq, { fn, at: now + ms, every: ms }); return seq; },
    clearInterval(id) { timers.delete(id); },
    document: {
      hidden: false, activeElement: null, body: element(),
      getElementById: id => (elements[id] ??= element()),
      addEventListener(name, fn) { docListeners[name] = fn; },
    },
  });
  vm.runInContext(read("../js/platform.js"), context);
  for (const file of ["brain", "player", "source-rollback"]) vm.runInContext(read(`../../web-shell/js/${file}.js`), context);
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").replace("module.exports = {", `
    applyFrameBlock = applySnapshots = setInputMode = function () {};
    module.exports = { state, handleWsEvent, executeCommand, diagnoseAndHandlePlaybackError, bindInput, cancelRollback, pushWsDeviceState,
  `), context);
  const { state, ...api } = context.module.exports;

  const video = {
    style: {}, currentTime: 0, duration: 7200, paused: true, seeking: false, error: null, src: "",
    videoWidth: 0, videoHeight: 0, readyState: 0,
    addEventListener(name, fn) { (listeners[name] ??= []).push(fn); },
    removeEventListener(name, fn) { listeners[name] = (listeners[name] ?? []).filter(f => f !== fn); },
    removeAttribute() { this.src = ""; },
    load() { Object.assign(this, { currentTime: 0, videoWidth: 0, videoHeight: 0, readyState: 0, error: null }); },
    play() { this.paused = false; return Promise.resolve(); },
    pause() {
      if (this.paused) return;
      this.paused = true;
      queueMicrotask(() => emit("pause"));
    },
  };
  const emit = name => { for (const fn of [...(listeners[name] ?? [])]) fn(); };

  const plays = [], releases = [], progress = [], outcomes = [], sent = [], sources = [];
  const brain = state.brain = new context.VelvetBrain.BrainClient();
  Object.assign(brain, { baseUrl: "http://192.168.1.50:7420", connected: true, wsConnected: true });
  brain.setViewer(viewer);
  let playReply = () => ({});
  let health = async () => ({ info: { wan: "online" } });
  brain.probeHealth = () => health();
  brain.getHomeRaw = async () => "{}";
  brain.getDirectTracks = async () => ({});
  brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: A, candidates: [A, B, C] });
  brain.playStream = async req => {
    plays.push(req);
    const n = plays.length;
    const reply = await playReply(req, n);
    return { url: `http://192.168.1.50:7420/${req.stream_id}.mkv`, playback_id: "pb-" + n, lease_id: "lease-" + n,
      stream_route: "brain_online", ...reply };
  };
  brain.releaseStream = async (lease, _keepalive, _viewer, abandoned) => { releases.push(abandoned ? { lease, abandoned } : lease); };
  brain.postProgress = async body => { progress.push(body); return { applied: true }; };
  brain.postPlaybackOutcome = async body => { outcomes.push(body.playback_id + ":" + body.result); };
  brain.sendWsEvent = body => sent.push(body);
  state.deviceProfile = { device_id: "tv-lg" };
  state.core = {
    abi: ABI, u32: () => 0, dpad() {}, feed() {}, setPlaybackMeta() {}, setPlaybackClock() {},
  };
  const player = state.player = new context.VelvetStarfishPlayer({
    video, brain, core: state.core,
    onStateChange(st) { if (st.yielded) { api.cancelRollback(); } },
    onPlaybackError: info => api.diagnoseAndHandlePlaybackError(info),
  });
  const realStart = player.start.bind(player);
  player.start = o => { sources.push(o); return realStart(o); };

  const t = {
    ...api, state, brain, player, video, plays, releases, progress, outcomes, sent, sources, emit, docListeners,
    toast: () => (elements.toast?.hidden === false ? elements.toast.textContent : null),
    onPlay(fn) { playReply = fn; },
    onHealth(fn) { health = fn; },
    /** Run the clock, optionally with the picture playing. */
    async run(ms, { playing = false } = {}) {
      const end = now + ms;
      while (now < end) {
        now += 100;
        if (playing && !video.paused) video.currentTime += 0.1;
        for (const [id, timer] of [...timers]) {
          if (timer.at > now || !timers.has(id)) continue;
          if (timer.every) timer.at += timer.every; else timers.delete(id);
          timer.fn();
          await flush();
        }
      }
      await flush();
    },
    frame() {
      Object.assign(video, { videoWidth: 1920, videoHeight: 1080, readyState: 4 });
      emit("loadedmetadata");
      emit("playing");
    },
    fail(code) { video.error = { code }; emit("error"); },
    async pick(cand, extra = {}) {
      // What the picker does: list the sources (a playGen bump), then name one.
      t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
      await flush();
      t.executeCommand({ cmd: "play_stream", stream_id: cand.id, media_id: MOVIE, resolve_id: state.resolvedSources.resolveId, ...extra });
      await flush();
    },
    async playA() {
      t.handleWsEvent({ type: "play_media", media_id: MOVIE });
      await flush();
      t.frame();
      await t.run(6000, { playing: true });
      video.currentTime = 600;
    },
    /** A plays to 600 s, then the viewer picks B. */
    async switchToB() {
      await t.playA();
      await t.pick(B);
    },
    /** Home, or the return from it. Needs bindInput(). */
    hide(hidden) {
      context.document.hidden = hidden;
      docListeners.visibilitychange();
    },
  };
  return t;
}

test("a manual switch is fenced to the playing source, and five good seconds end the trial", async () => {
  const t = shell();
  await t.switchToB();
  assert.equal(t.plays[1].expected_playback_id, "pb-1");
  assert.equal(t.plays[1].strict_expected_playback_id, true);
  assert.equal(t.plays[1].start_secs, 600);
  assert.equal(t.state.rollback.state, "starting");
  t.frame();
  await t.run(3000, { playing: true });
  assert.equal(t.state.rollback.state, "proving");
  await t.run(4000, { playing: true });
  assert.equal(t.state.rollback.state, "idle");
  assert.equal(t.state.lastLaunchOpts.candidate.id, B.id);
  t.fail(3);
  await flush();
  assert.equal(t.plays.length, 2, "a later failure is B's own");
});

test("an early decode error goes back once, at the saved place, and says why once it plays", async () => {
  const t = shell();
  await t.switchToB();
  const calls = [];
  t.brain.releaseStream = async lease => { await flush(); calls.push("release " + lease); };
  t.onPlay(req => { calls.push("play " + req.stream_id); });
  t.frame();
  const reports = t.progress.length, states = t.sent.length;
  t.fail(3);
  // What the emptied element still fires says nothing about the title.
  t.emit("error");
  t.emit("pause");
  t.emit("timeupdate");
  t.pushWsDeviceState();
  assert.equal(t.sent.length, states);
  assert.equal(t.progress.length, reports, "nothing is reported for the failed source");
  await t.run(500);
  assert.deepEqual(calls, ["release lease-2", "play " + A.id], "B's reservation goes first");
  const back = t.plays[2];
  assert.equal(back.expected_playback_id, "pb-2");
  assert.equal(back.strict_expected_playback_id, true);
  assert.equal(back.start_secs, 600);
  assert.deepEqual(t.outcomes, ["pb-2:decoder_error"]);
  assert.equal(t.player.playbackId, "pb-3");
  assert.notEqual(t.toast(), copy.decode, "not before it plays");
  t.frame();
  await t.run(600, { playing: true });
  assert.equal(t.toast(), copy.decode);
  assert.equal(t.state.rollback.state, "idle");
  // The restored source is on its own now.
  t.fail(3);
  await t.run(1000);
  assert.equal(t.plays.length, 3);
});

test("a load error skips the code 4 retry, blames no decoder, and survives opening Sources", async () => {
  const t = shell();
  await t.switchToB();
  const answer = Promise.withResolvers();
  t.onHealth(() => answer.promise);
  t.fail(4);
  await flush();
  t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
  await flush();
  answer.resolve({ info: { wan: "online" } });
  await flush();
  assert.equal(t.plays.length, 3);
  assert.equal(t.plays[2].stream_id, A.id);
  assert.deepEqual(t.outcomes, []);
  t.frame();
  await t.run(600, { playing: true });
  assert.equal(t.toast(), copy.start);
});

test("no picture for 25 s, or one frame and a stall, both go back; a pause does neither", async () => {
  for (const frames of [0, 1]) {
    const t = shell({ viewer: frames ? "guest" : "" });
    await t.switchToB();
    if (frames) t.frame();
    t.player.pause();
    await t.run(60_000);
    assert.equal(t.plays.length, 2, "paused");
    t.player.play();
    await t.run(20_000);
    assert.equal(t.plays.length, 2);
    await t.run(7000);
    assert.equal(t.plays.length, 3);
    assert.equal(t.plays[2].stream_id, A.id);
    t.frame();
    await t.run(600, { playing: true });
    assert.equal(t.toast(), copy.start);
  }
});

test("data that arrives late cannot play or move behind the hold of a stalled source", async () => {
  const t = shell();
  await t.switchToB();
  t.frame();
  await t.run(4000, { playing: true });
  const at = t.video.currentTime;
  t.onHealth(async () => { throw new Error("offline"); });
  await t.run(26_000);
  const reports = t.progress.length;
  assert.equal(t.state.recoveryHold.layer, "B");
  assert.equal(t.video.src, "", "the loader is gone");
  t.frame();
  t.emit("canplay");
  t.emit("timeupdate");
  await t.run(20_000, { playing: true });
  assert.equal(t.video.paused, true);
  assert.equal(t.player.active, true);
  assert.equal(t.player.position(), at);
  assert.equal(t.state.recoveryHold.pos, at);
  t.pushWsDeviceState();
  assert.equal(t.sent.at(-1).now_playing.position_secs, at);
  assert.equal(t.sent.at(-1).now_playing.paused, false, "still meant to play");
  assert.equal(t.progress.length, reports, "nothing is reported");
  // It resumes by itself, from there.
  t.onHealth(async () => ({ info: { wan: "online" } }));
  await t.run(6000);
  assert.equal(t.plays.length, 3);
  assert.equal(t.plays[2].start_secs, at);
  assert.equal(t.player.playbackId, "pb-3");
  assert.equal(t.video.paused, false);
});

test("Back on a pick made over a stalled source opens that source again where it was", async () => {
  const t = shell();
  t.bindInput();
  await t.switchToB();
  t.onHealth(async () => { throw new Error("offline"); });
  await t.run(26_000);
  assert.equal(t.state.recoveryHold.layer, "B");
  t.onHealth(async () => ({ info: { wan: "online" } }));
  t.onPlay(req => (req.stream_id === C.id ? new Promise(() => {}) : {}));
  await t.pick(C);
  assert.equal(t.plays[2].start_secs, 600);
  t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
  await flush();
  assert.deepEqual([t.plays[3].stream_id, t.plays[3].start_secs, ...fence(t.plays[3])], [B.id, 600, "pb-2", undefined, 3]);
  assert.equal(t.player.playbackId, "pb-4");
  assert.equal(t.video.paused, false);
});

test("a pick that fails over an outage's hold leaves the hold to bring the source back", async () => {
  const offline = async () => { throw new Error("offline"); };
  const refusals = [{ networkError: true }, { code: "PIN_CONFLICT", status: 409 }, { code: "ADDON_SOURCE_GONE", status: 502 }];
  for (const stalls of [true, false]) {
    for (const refusal of refusals) {
      const name = `${stalls ? "stalled" : "failed"}, ${refusal.code ?? "network"}`;
      const t = shell();
      await (stalls ? t.switchToB() : t.playA());
      const held = t.player.playbackId, source = stalls ? B.id : A.id;
      t.onHealth(offline);
      if (stalls) await t.run(26_000);
      else t.fail(2);
      await flush();
      const hold = t.state.recoveryHold;
      assert.equal(hold.layer, "B", name);
      t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
      await t.run(20_000);
      t.onPlay(req => { if (req.stream_id === C.id) throw Object.assign(new Error("no"), refusal); });
      await t.pick(C);
      assert.equal(t.state.recoveryHold, hold, name);
      assert.equal(t.player.active, true, name);
      assert.equal(t.player.playbackId, held, name);
      t.onHealth(async () => ({ info: { wan: "online" } }));
      await t.run(6000);
      const back = t.plays.at(-1);
      assert.deepEqual([back.stream_id, back.start_secs, back.expected_playback_id], [source, 600, held], name);
      assert.equal(t.player.playbackId, "pb-" + t.plays.length, name);
      assert.equal(t.state.recoveryHold, null, name);
    }
  }
});

test("a recovery answered while a pick resolves loses to it, and is tried again if the pick fails", async () => {
  for (const fails of [true, false]) {
    const t = shell();
    await t.playA();
    let up = false;
    t.onHealth(async () => { if (!up) throw new Error("offline"); return { info: { wan: "online" } }; });
    t.fail(2);
    await flush();
    up = true;
    const recovery = Promise.withResolvers(), pick = Promise.withResolvers();
    t.onPlay((_req, n) => [, , recovery.promise, pick.promise][n]);
    await t.run(4000);
    assert.equal(t.plays.length, 2);
    await t.pick(B);
    recovery.resolve({});
    await flush();
    assert.equal(t.player.playbackId, "pb-1");
    assert.deepEqual(t.releases.at(-1), { lease: "lease-2", abandoned: "pb-2" });
    if (fails) pick.reject(Object.assign(new Error("gone"), { status: 502, code: "ADDON_SOURCE_GONE" }));
    else pick.resolve({});
    await t.run(8000);
    assert.deepEqual(t.plays.map(r => r.stream_id), fails ? [A.id, A.id, B.id, A.id] : [A.id, A.id, B.id]);
    assert.equal(t.player.playbackId, fails ? "pb-4" : "pb-3");
    assert.equal(t.state.recoveryHold, null);
  }
});

test("a recovery sent before a pick cannot end the hold once that pick fails or is cancelled", async () => {
  const superseded = () => Object.assign(new Error("moved"), { status: 409, code: "SUPERSEDED" });
  for (const how of ["fails", "cancelled"]) {
    for (const late of ["before the next check", "during the next check"]) {
      const name = `${how}, ${late}`;
      const t = shell();
      t.bindInput();
      await t.playA();
      let up = false;
      t.onHealth(async () => { if (!up) throw new Error("offline"); return { info: { wan: "online" } }; });
      t.fail(2);
      await flush();
      const hold = t.state.recoveryHold;
      up = true;
      const old = Promise.withResolvers(), pick = Promise.withResolvers(), fresh = Promise.withResolvers();
      t.onPlay((_req, n) => [, , old.promise, pick.promise, fresh.promise][n]);
      await t.run(4000);
      assert.equal(t.plays.length, 2, name);
      await t.pick(B);
      // Held back so that the late answer can land first.
      const probe = Promise.withResolvers();
      t.onHealth(() => probe.promise);
      if (how === "fails") pick.reject(Object.assign(new Error("gone"), { status: 502, code: "ADDON_SOURCE_GONE" }));
      else t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
      await flush();
      await t.run(6000);
      if (late === "during the next check") {
        probe.resolve({ info: { wan: "online" } });
        await flush();
        assert.equal(t.plays.length, 4, name);
      }
      old.reject(superseded());
      await flush();
      assert.equal(t.state.recoveryHold, hold, name);
      assert.equal(t.player.yielded, false, name);
      assert.notEqual(t.toast(), "Playback moved to another device", name);
      probe.resolve({ info: { wan: "online" } });
      await t.run(12_000);
      assert.deepEqual(t.plays.map(r => r.stream_id), [A.id, A.id, B.id, A.id], name + ": one fresh recovery");
      assert.equal(t.plays[3].expected_playback_id, "pb-1", name);
      fresh.resolve({});
      await flush();
      assert.equal(t.player.playbackId, "pb-4", name);
      assert.equal(t.state.recoveryHold, null, name);
    }
  }
});

test("a health check sent before a pick says nothing once that pick fails", async () => {
  for (const healthy of [true, false]) {
    const t = shell();
    await t.playA();
    t.onHealth(async () => { throw new Error("offline"); });
    t.fail(2);
    await flush();
    const hold = t.state.recoveryHold, old = Promise.withResolvers();
    t.onHealth(() => old.promise);
    await t.run(3000);
    assert.equal(hold.probeInFlight, true);
    t.onPlay(req => { if (req.stream_id === B.id) throw Object.assign(new Error("gone"), { status: 502, code: "ADDON_SOURCE_GONE" }); });
    await t.pick(B);
    if (healthy) old.resolve({ info: { wan: "online" } });
    else old.reject(new Error("offline"));
    await flush();
    assert.equal(t.state.recoveryHold, hold);
    assert.equal(t.plays.length, 2, "the old check starts nothing");
    t.onHealth(async () => ({ info: { wan: "online" } }));
    await t.run(6000);
    assert.deepEqual(t.plays.map(r => r.stream_id), [A.id, B.id, A.id]);
    assert.equal(t.player.playbackId, "pb-3");
  }
});

test("a pick answered behind another app waits there, silent, for Play in front", async () => {
  for (const over of ["playing", "held"]) {
    const t = shell();
    t.bindInput();
    await t.playA();
    if (over === "held") {
      t.onHealth(async () => { throw new Error("offline"); });
      t.fail(2);
      await flush();
      assert.equal(t.state.recoveryHold.layer, "B");
    }
    const reply = Promise.withResolvers();
    t.onPlay(() => reply.promise);
    await t.pick(B);
    t.hide(true);
    reply.resolve({});
    await flush();
    assert.equal(t.player.playbackId, "pb-2", over);
    assert.equal(t.state.recoveryHold, null, over);
    assert.equal(t.video.paused, true, over);
    assert.equal(t.player.playWhenReady, false, over);
    for (const ev of [{ type: "playback_control", action: "play" }, { type: "playback_control", action: "toggle" }, { type: "play_pause" }]) {
      t.handleWsEvent(ev);
      await flush();
      assert.equal(t.video.paused, true, `${over}, ${ev.action ?? ev.type} while hidden`);
    }
    await t.run(60_000);
    assert.equal(t.player.playbackId, "pb-2", over + ": no time runs out there");
    t.hide(false);
    await flush();
    assert.equal(t.video.paused, true, over);
    t.handleWsEvent({ type: "playback_control", action: "play" });
    assert.equal(t.video.paused, false, over);
  }
});

test("a remote's Play does not resume a paused source behind another app, but can still pause one", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  t.hide(true);
  for (const action of ["play", "toggle"]) {
    t.handleWsEvent({ type: "playback_control", action });
    await flush();
    assert.equal(t.video.paused, true, action);
    assert.equal(t.player.playWhenReady, false, action);
  }
  t.hide(false);
  assert.equal(t.video.paused, true);
  t.handleWsEvent({ type: "playback_control", action: "play" });
  assert.equal(t.video.paused, false);
  t.hide(true);
  t.video.paused = false; // a TV that plays on regardless
  t.handleWsEvent({ type: "playback_control", action: "toggle" });
  assert.equal(t.video.paused, true);
});

test("Play behind another app opens a held source only once the app is back", async () => {
  // Held by an outage, already asking for its stream again, or stalled with no hold at all.
  for (const how of ["held", "resuming", "stalled"]) {
    const t = shell();
    t.bindInput();
    await t.switchToB();
    t.onHealth(async () => { throw new Error("offline"); });
    await t.run(26_000);
    assert.equal(t.state.recoveryHold.layer, "B");
    assert.ok(t.player.stalled);
    t.onHealth(async () => ({ info: { wan: "online" } }));
    const reply = Promise.withResolvers();
    if (how === "resuming") {
      t.onPlay((_req, n) => (n === 3 ? reply.promise : {}));
      await t.run(6000);
      assert.equal(t.plays.length, 3);
    }
    if (how === "stalled") {
      // What a catch on the phone and its Undo leave behind.
      t.cancelRollback();
      t.state.recoveryHold = null;
    }
    t.hide(true);
    t.handleWsEvent({ type: "playback_control", action: "play" });
    const asked = t.plays.length;
    reply.resolve({});
    await t.run(30_000);
    assert.equal(t.plays.length, asked, how);
    assert.equal(t.player.playbackId, "pb-2", how);
    assert.equal(t.video.paused, true, how);
    t.hide(false);
    await flush();
    assert.equal(t.plays.length, asked + 1, how);
    assert.equal(t.plays.at(-1).stream_id, B.id, how);
    assert.equal(t.player.playbackId, "pb-" + t.plays.length, how);
    assert.equal(t.video.paused, false, how);
  }
});

test("a stalled source that was paused stays paused, and says so, when its pick is cancelled", async () => {
  const t = shell();
  t.bindInput();
  await t.switchToB();
  t.onHealth(async () => { throw new Error("offline"); });
  await t.run(26_000);
  t.state.recoveryHold = null;
  t.player.pause();
  t.onPlay(() => new Promise(() => {}));
  await t.pick(C);
  t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
  await t.run(10_000);
  assert.equal(t.plays.length, 3);
  assert.equal(t.toast(), "Paused — press Play to resume when reconnected.");
});

test("a load-error retry answered after Pause or Home waits for Play", async () => {
  const press = { pause: t => t.handleWsEvent({ type: "playback_control", action: "pause" }), home: t => t.hide(true) };
  for (const [how, leave] of Object.entries(press)) {
    for (const answered of [true, false]) {
      const name = `${how}, ${answered ? "answered" : "refused"}`;
      const t = shell();
      t.bindInput();
      await t.playA();
      const retry = Promise.withResolvers();
      t.onPlay((_req, n) => (n === 2 ? retry.promise : {}));
      t.fail(4);
      await flush();
      assert.equal(t.plays.length, 2, name);
      leave(t);
      if (answered) retry.resolve({});
      else retry.reject(Object.assign(new Error("gone"), { status: 502, code: "ADDON_SOURCE_GONE" }));
      await t.run(30_000);
      assert.equal(t.plays.length, 2, name);
      assert.equal(t.player.playbackId, "pb-1", name);
      assert.equal(t.state.recoveryHold.paused, true, name);
      if (answered) assert.deepEqual(t.releases.at(-1), { lease: "lease-2", abandoned: "pb-2" }, name);
      if (how === "home") t.hide(false);
      await t.run(1000);
      assert.equal(t.plays.length, 2, name + ": still paused");
      t.handleWsEvent({ type: "play_pause" });
      await flush();
      assert.deepEqual([t.plays[2].stream_id, t.plays[2].start_secs], [A.id, 600], name);
      assert.equal(t.player.playbackId, "pb-3", name);
      assert.equal(t.video.paused, false, name);
    }
  }
});

test("a report the replaced source could not send is not sent once the Brain is back", async () => {
  for (const when of ["queued before the switch", "failed by the switch"]) {
    const t = shell();
    await t.playA();
    delete t.brain.postProgress;
    const sent = [];
    let up = false;
    t.brain.requestJson = async (path, opts) => {
      if (!up) throw new Error("offline");
      sent.push(JSON.parse(opts.body).playback_id);
      return { applied: true };
    };
    if (when === "queued before the switch") {
      t.player.pause();
      await flush();
      assert.equal(t.brain._queuedFinalProgress.body.playback_id, "pb-1");
    }
    await t.pick(B);
    await flush();
    up = true;
    t.brain.flushQueuedProgress();
    await flush();
    assert.equal(sent.includes("pb-1"), false, when);
    // B's own last report still waits for the Brain.
    sent.length = 0;
    up = false;
    t.frame();
    t.video.currentTime = 700;
    t.executeCommand({ cmd: "stop" });
    await flush();
    up = true;
    t.brain.flushQueuedProgress();
    await flush();
    assert.deepEqual(sent, ["pb-2"], when);
  }
});

test("a late answer about the failed source says nothing about the restored one", async () => {
  for (const healthy of [true, false]) {
    const t = shell();
    await t.switchToB();
    const probe = Promise.withResolvers();
    t.onHealth(() => probe.promise);
    t.fail(4);
    t.fail(3);
    await t.run(200);
    assert.equal(t.player.playbackId, "pb-3");
    if (healthy) probe.resolve({ info: { wan: "online" } });
    else probe.reject(new Error("offline"));
    await flush();
    assert.equal(t.player.active, true);
    assert.equal(t.state.recoveryHold, null);
    t.frame();
    await t.run(600, { playing: true });
    assert.equal(t.toast(), copy.decode);
    assert.equal(t.state.rollback.state, "idle");
  }
});

test("a restored source that never shows a picture ends in the same notice", async () => {
  const t = shell();
  await t.switchToB();
  t.fail(3);
  await t.run(200);
  assert.equal(t.player.playbackId, "pb-3");
  t.player.pause();
  await t.run(60_000);
  assert.equal(t.player.active, true, "a pause is not a stall");
  t.player.play();
  await t.run(24_000);
  assert.equal(t.player.active, true);
  await t.run(2000);
  assert.equal(t.player.active, false);
  assert.equal(t.toast(), copy.failed);
  assert.equal(t.plays.length, 3, "no second revert");
});

test("a source that fails with nobody watching goes back once they press Play", async () => {
  for (const how of ["paused", "hidden"]) {
    for (const code of [3, 4]) {
      const name = `${how}, code ${code}`;
      const t = shell();
      t.bindInput();
      await t.switchToB();
      t.frame();
      await flush();
      if (how === "hidden") t.hide(true);
      else t.player.pause();
      t.fail(code);
      await t.run(40_000);
      assert.equal(t.plays.length, 2, name);
      assert.equal(t.toast(), "Paused — press Play to resume.", name);
      if (how === "hidden") {
        t.handleWsEvent({ type: "playback_control", action: "play" });
        await t.run(1000);
        assert.equal(t.plays.length, 2, "not behind another app");
        t.hide(false);
      } else {
        t.handleWsEvent({ type: "play_pause" });
      }
      await t.run(200);
      assert.equal(t.plays[2].stream_id, A.id, name);
      assert.deepEqual(fence(t.plays[2]), ["pb-2", true, 2], name);
      assert.equal(t.video.paused, false, name);
    }
  }
});

test("Home during the revert leaves the restored source paused", async () => {
  const t = shell();
  t.bindInput();
  await t.switchToB();
  const reply = Promise.withResolvers();
  t.onPlay(() => reply.promise);
  t.fail(3);
  await t.run(200);
  t.hide(true);
  reply.resolve({});
  await flush();
  assert.equal(t.player.playbackId, "pb-3");
  assert.equal(t.video.paused, true, "no sound behind another app");
  await t.run(60_000);
  assert.equal(t.player.active, true, "nor does it time out there");
  t.hide(false);
  t.handleWsEvent({ type: "play_pause" });
  assert.equal(t.video.paused, false);
  t.frame();
  await t.run(600, { playing: true });
  assert.equal(t.toast(), copy.decode);
});

test("a recovery that cannot be played goes back once, under the lease it was given", async () => {
  for (const url of [null, "javascript:alert(1)"]) {
    const t = shell();
    await t.switchToB();
    let up = false;
    t.onHealth(async () => { if (!up) throw new Error("offline"); return { info: { wan: "online" } }; });
    t.onPlay(req => (req.stream_id === B.id ? { url } : {}));
    t.fail(2);
    await flush();
    up = true;
    await t.run(8000);
    assert.deepEqual(t.plays.map(r => r.stream_id), [A.id, B.id, B.id, A.id], "no retry loop on " + url);
    assert.deepEqual(fence(t.plays[3]), ["pb-3", true, 3], "the rollback outranks the recovery");
    assert.ok(t.releases.includes("lease-3"));
    assert.equal(t.player.playbackId, "pb-4");
    assert.equal(t.state.recoveryHold, null);
  }
});

test("a recovery answered after Pause gives the title back to the held source", async () => {
  const t = shell();
  await t.switchToB();
  let up = false;
  t.onHealth(async () => { if (!up) throw new Error("offline"); return { info: { wan: "online" } }; });
  t.fail(2);
  await flush();
  up = true;
  const reply = Promise.withResolvers();
  t.onPlay((_req, n) => (n === 3 ? reply.promise : {}));
  await t.run(4000);
  assert.equal(t.plays.length, 3);
  t.handleWsEvent({ type: "playback_control", action: "pause" });
  reply.resolve({});
  await flush();
  assert.deepEqual(t.releases.at(-1), { lease: "lease-3", abandoned: "pb-3" });
  assert.equal(t.player.playbackId, "pb-2");
  t.handleWsEvent({ type: "play_pause" });
  await t.run(1000);
  assert.equal(t.player.playbackId, "pb-4");
});

test("a restored source that is gone, or fails too, ends in one clear notice", async () => {
  const errors = [["PLAYBACK_EXPIRED", 410], ["PIN_CONFLICT", 409], [undefined, undefined]];
  for (const [code, status] of errors) {
    const t = shell();
    await t.switchToB();
    t.onPlay(() => { throw Object.assign(new Error("no"), { code, status }); });
    t.fail(3);
    await t.run(1000);
    assert.equal(t.player.active, false);
    assert.equal(t.toast(), copy.failed);
    assert.equal(t.plays.length, 3);
    assert.equal(t.state.rollback.state, "idle");
  }
  for (const code of [3, 4]) {
    const t = shell();
    await t.switchToB();
    t.fail(3);
    await t.run(200);
    assert.equal(t.player.playbackId, "pb-3");
    t.fail(code);
    await t.run(1000);
    assert.equal(t.player.active, false);
    assert.equal(t.toast(), copy.failed);
    assert.equal(t.plays.length, 3, "no second revert and no retry");
  }
});

test("another screen taking the title during the revert wins over it", async () => {
  // The Brain refuses the restored play.
  let t = shell();
  await t.switchToB();
  t.onPlay(() => { throw Object.assign(new Error("no"), { code: "SUPERSEDED", status: 409 }); });
  t.fail(3);
  await t.run(500);
  assert.equal(t.player.active, false, "never a blank held screen");
  assert.equal(t.toast(), "Playback moved to another device");

  // Or it announces the move while the restored play is on its way.
  t = shell();
  await t.switchToB();
  const reply = Promise.withResolvers();
  t.onPlay(() => reply.promise);
  t.fail(3);
  await t.run(200);
  const moved = { type: "playhead_moved", media_id: MOVIE, playback_id: "phone", epoch: 9, position_secs: 640 };
  t.handleWsEvent({ ...moved, owner_device: "tv-lg" });
  assert.equal(t.player.active, true, "our own move is not a handoff");
  t.handleWsEvent(moved);
  assert.equal(t.player.active, false);
  reply.resolve({});
  await flush();
  assert.equal(t.player.active, false);
  assert.deepEqual(t.releases.slice(-1), ["lease-3"]);

  // One that does not say where it got to is no reason to touch the bookmark.
  t = shell();
  await t.switchToB();
  t.onPlay(() => new Promise(() => {}));
  t.fail(3);
  await t.run(200);
  const indexed = [];
  t.brain.indexProgress = p => indexed.push(p.position_secs);
  t.handleWsEvent({ ...moved, position_secs: null });
  assert.equal(t.player.active, false);
  assert.deepEqual(indexed, []);

  // While B is still on trial, the ordinary yield also drops the way back.
  t = shell();
  await t.switchToB();
  t.handleWsEvent({ ...moved, prev_playback_id: "pb-2" });
  assert.equal(t.player.yielded, true);
  assert.equal(t.state.rollback.state, "idle");
});

test("Back during a revert, a stop, a new title and a viewer change all cancel it", async () => {
  const cancels = {
    "remote back": t => t.docListeners.keydown({ keyCode: 461, preventDefault() {} }),
    "phone back": t => t.handleWsEvent({ type: "dpad", action: "back" }),
    stop: t => t.handleWsEvent({ type: "stop" }),
    "another title": t => t.handleWsEvent({ type: "play_media", media_id: "movie:8" }),
    "another viewer": t => { t.executeCommand({ cmd: "stop" }); t.brain.setViewer("guest"); },
  };
  for (const [name, cancel] of Object.entries(cancels)) {
    const t = shell();
    t.bindInput();
    await t.switchToB();
    const reply = Promise.withResolvers();
    t.onPlay(req => (req.expected_playback_id === "pb-2" ? reply.promise : {}));
    t.fail(3);
    await t.run(200);
    assert.equal(t.player.detached, true, name);
    cancel(t);
    await flush();
    reply.resolve({});
    await flush();
    assert.ok(t.releases.includes("lease-3"), name + " releases the late play");
    assert.equal(t.player.playbackId === "pb-3", false, name);
    assert.equal(t.player.active, name === "another title", name);
    assert.equal(t.state.rollback.state, "idle", name);
  }
});

test("a newer pick drops the old way back and starts its own", async () => {
  const t = shell();
  await t.switchToB();
  await t.pick(C);
  assert.equal(t.plays[2].expected_playback_id, "pb-2");
  assert.equal(t.state.rollback.state, "idle", "B never showed a frame, so nothing is worth keeping");
  t.fail(3);
  await t.run(500);
  assert.equal(t.plays.length, 3, "A is not carried onto C");
});

test("switches dropped before they start give the playhead back and leave the video alone", async () => {
  const t = shell();
  t.bindInput();
  t.handleWsEvent({ type: "play_media", media_id: MOVIE });
  await flush();
  t.frame();
  await t.run(6000, { playing: true });
  const pending = [];
  t.onPlay(req => { const p = Promise.withResolvers(); pending.push(p); return p.promise; });
  await t.pick(B);
  assert.equal(t.state.lastLaunchOpts.candidate.id, A.id, "B is not what a recovery would replay yet");
  t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
  assert.equal(t.toast(), "Cancelled");
  // C is picked while B is unanswered. The lease may be B's for a moment: C outranks it.
  await t.pick(C);
  assert.deepEqual(t.plays.slice(1).map(fence), [["pb-1", true, 1], ["pb-1", true, 2]]);
  t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
  pending[0].resolve({});
  pending[1].resolve({});
  await flush();
  assert.deepEqual(t.releases, [{ lease: "lease-2", abandoned: "pb-2" }, { lease: "lease-3", abandoned: "pb-3" }]);
  assert.equal(t.player.playbackId, "pb-1");
  assert.equal(t.player.active, true);
  await t.pick(B);
  assert.deepEqual(fence(t.plays[3]), ["pb-1", true, 3]);
});

test("a cancelled switch answered after a newer one started gives nothing back", async () => {
  const t = shell();
  t.bindInput();
  await t.playA();
  const slow = Promise.withResolvers();
  t.onPlay(req => (req.stream_id === B.id ? slow.promise : {}));
  await t.pick(B);
  t.docListeners.keydown({ keyCode: 461, preventDefault() {} });
  await t.pick(C);
  assert.equal(t.player.playbackId, "pb-3");
  slow.resolve({});
  await flush();
  // Handing pb-2 back would return the title to A, which C has already replaced.
  assert.ok(t.releases.includes("lease-2"));
  assert.equal(t.releases.some(r => r.abandoned), false);
  assert.equal(t.player.playbackId, "pb-3");
  assert.equal(t.state.rollback.state, "starting", "A is still the way back from C");
});

test("the pick after a lost reply is still fenced, and outranks it", async () => {
  const t = shell();
  await t.playA();
  t.onPlay(() => { throw Object.assign(new Error("reset"), { networkError: true }); });
  await t.pick(B);
  assert.equal(t.player.playbackId, "pb-1", "A plays on");
  t.onPlay(() => ({}));
  await t.pick(C);
  assert.deepEqual(t.plays.slice(1).map(fence), [["pb-1", true, 1], ["pb-1", true, 2]]);
  assert.equal(t.player.playbackId, "pb-3");
});

test("the old source failing while its replacement resolves never comes back over it", async () => {
  for (const failsFirst of [true, false]) {
    for (const wan of ["online", "offline"]) {
      const t = shell();
      await t.playA();
      const probe = Promise.withResolvers(), reply = Promise.withResolvers();
      t.onHealth(() => probe.promise);
      t.onPlay(req => (req.stream_id === B.id ? reply.promise : {}));
      if (failsFirst) t.fail(4);
      await t.pick(B);
      if (!failsFirst) t.fail(4);
      // The Brain's health arrives while B still resolves, or only once B is on screen.
      if (!failsFirst) probe.resolve({ info: { wan } });
      await t.run(8000);
      reply.resolve({});
      await flush();
      probe.resolve({ info: { wan } });
      await t.run(8000);
      const name = `fails ${failsFirst ? "before" : "after"} the pick, ${wan}`;
      assert.deepEqual(t.plays.map(r => r.stream_id), [A.id, B.id], name);
      assert.equal(t.player.playbackId, "pb-2", name);
      assert.equal(t.player.active, true, name);
      assert.equal(t.state.recoveryHold, null, name);
      assert.deepEqual(t.outcomes, [], name);
    }
  }
});

test("a retry of the old source already on its way loses to the pick made meanwhile", async () => {
  const t = shell();
  await t.playA();
  const retry = Promise.withResolvers();
  t.onPlay(req => (req.stream_id === A.id ? retry.promise : {}));
  t.fail(4);
  await flush();
  assert.deepEqual(fence(t.plays[1]), ["pb-1", undefined, 1]);
  await t.pick(B);
  assert.deepEqual(fence(t.plays[2]), ["pb-1", true, 2]);
  retry.resolve({});
  await flush();
  assert.equal(t.player.playbackId, "pb-3");
  assert.deepEqual(t.releases.filter(r => r === "lease-2" || r.lease === "lease-2"), ["lease-2"]);
});

test("an automatic backup dropped for a pick gives the playhead back, so the pick is not refused", async () => {
  const t = shell();
  await t.playA();
  // The Brain's side: a play takes the title when asked, a strict one only from its holder.
  let holder = "pb-1";
  const backup = Promise.withResolvers();
  t.onPlay((req, n) => {
    if (req.strict_expected_playback_id && req.expected_playback_id !== holder) {
      throw Object.assign(new Error("moved"), { status: 409, code: "SUPERSEDED" });
    }
    holder = "pb-" + n;
    return n === 2 ? backup.promise : {};
  });
  const release = t.brain.releaseStream;
  t.brain.releaseStream = async (lease, keepalive, viewer, abandoned) => {
    if (abandoned && abandoned === holder) holder = "pb-1";
    return release(lease, keepalive, viewer, abandoned);
  };
  t.fail(3);
  await flush();
  assert.deepEqual([t.plays[1].stream_id, ...fence(t.plays[1])], [B.id, undefined, undefined, undefined]);
  t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
  await flush();
  backup.resolve({});
  await flush();
  assert.deepEqual(t.releases, [{ lease: "lease-2", abandoned: "pb-2" }]);
  await t.pick(C);
  assert.deepEqual([t.plays[2].stream_id, ...fence(t.plays[2])], [C.id, "pb-1", true, 1]);
  assert.equal(t.player.playbackId, "pb-3");
  assert.equal(t.player.yielded, false);
});

test("a phone's play of the same title is not fenced, but dropping it gives the playhead back too", async () => {
  const t = shell();
  t.handleWsEvent({ type: "play_media", media_id: MOVIE });
  await flush();
  t.frame();
  await t.run(6000, { playing: true });
  const reply = Promise.withResolvers();
  t.onPlay(() => reply.promise);
  t.handleWsEvent({ type: "play_media", media_id: MOVIE, stream_id: B.id });
  await flush();
  assert.equal(t.plays[1].expected_playback_id, undefined);
  t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
  reply.resolve({});
  await flush();
  assert.deepEqual(t.releases, [{ lease: "lease-2", abandoned: "pb-2" }]);
  assert.equal(t.player.playbackId, "pb-1");
});

test("the same source, a source that never played and a direct refusal arm nothing", async () => {
  let t = shell();
  await t.switchToB();
  t.frame();
  await t.run(6000, { playing: true });
  await t.pick({ ...B });
  assert.equal(t.state.rollback.state, "idle", "same source");

  t = shell();
  t.handleWsEvent({ type: "play_media", media_id: MOVIE });
  await flush();
  await t.pick(B);
  assert.equal(t.state.rollback.state, "idle", "nothing had rendered");

  t = shell();
  t.handleWsEvent({ type: "play_media", media_id: MOVIE });
  await flush();
  t.frame();
  await t.run(6000, { playing: true });
  t.onPlay(() => ({ url: "javascript:alert(1)" }));
  await t.pick(B);
  assert.equal(t.player.playbackId, "pb-1", "a refused URL never tears down what plays");
  assert.equal(t.state.lastLaunchOpts.candidate.id, A.id);
  assert.deepEqual(t.releases, [{ lease: "lease-2", abandoned: "pb-2" }]);
});

test("a season offer is not replayed, an explicit choice stays explicit", async () => {
  const t = shell();
  t.brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: null, candidates: [A, B] });
  await t.switchToB(); // no automatic pick: the list opens and B is chosen from it
  t.frame();
  await t.run(6000, { playing: true });
  Object.assign(t.state.lastLaunchOpts.candidate, { season_choice: "offer", season_revision: 1 });
  await t.pick(A);
  t.fail(3);
  await t.run(200);
  const back = t.plays.at(-1);
  assert.equal(back.stream_id, B.id);
  assert.equal(back.manual_choice, true);
  assert.equal(back.season_choice, undefined);
  assert.equal(back.candidate.season_choice, undefined);
});

test("an outage holds the trial; recovery resumes it under the new id, a dead source goes back", async () => {
  for (const recovers of [true, false]) {
    const t = shell();
    await t.switchToB();
    let up = false;
    t.onHealth(async () => { if (!up) throw new Error("offline"); return { info: { wan: "online" } }; });
    t.frame();
    t.fail(2);
    await flush();
    assert.equal(t.state.recoveryHold.layer, "B");
    assert.equal(t.state.rollback.state, "suspended");
    // Opening Sources over the hold must not strand it.
    t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
    await t.run(60_000);
    assert.equal(t.plays.length, 2);
    up = true;
    if (!recovers) {
      t.onPlay(req => {
        if (req.stream_id === B.id) throw Object.assign(new Error("gone"), { status: 502, code: "ADDON_SOURCE_GONE" });
      });
    }
    await t.run(6000);
    assert.equal(t.plays[2].stream_id, B.id);
    assert.equal(t.plays[2].expected_playback_id, "pb-2");
    assert.equal(t.state.recoveryHold, null);
    if (recovers) {
      assert.equal(t.state.rollback.state, "starting");
      t.fail(3);
      await t.run(200);
      assert.equal(t.plays[3].expected_playback_id, "pb-3", "fenced to the recovered lease");
    }
    assert.equal(t.plays[3].stream_id, A.id);
    assert.equal(t.plays[3].start_secs, 600);
  }
});

test("without internet a local source comes straight back; an online one waits", async () => {
  for (const local of [true, false]) {
    const t = shell();
    t.onPlay(req => ({ stream_route: local && req.stream_id === A.id ? "local" : "brain_online" }));
    await t.switchToB();
    t.onHealth(async () => ({ info: { wan: "offline" } }));
    t.fail(2);
    await t.run(200);
    assert.equal(t.plays.length, local ? 3 : 2);
    assert.equal(t.state.recoveryHold?.layer ?? null, local ? null : "C");
    assert.deepEqual(t.outcomes, [], "an outage is never held against a source");
  }
});
