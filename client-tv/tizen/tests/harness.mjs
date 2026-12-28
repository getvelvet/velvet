// A fake clock, a strict AVPlay, and the shipped shell wired to both.
import fs from "node:fs";
import vm from "node:vm";
import ABI from "../../web-shell/js/abi_layout.js";

export const read = rel => fs.readFileSync(new URL("../../" + rel, import.meta.url), "utf8");
export const settle = async () => { for (let i = 0; i < 4; i++) await new Promise(r => setImmediate(r)); };

/** Timers that run in order when told to. `onAdvance(ms)` sees time pass before each one. */
export class Clock {
  constructor() {
    this.now = 1_000_000;
    this.seq = 0;
    this.timers = new Map();
    this.onAdvance = () => {};
    const set = (fn, ms, every) => {
      this.timers.set(++this.seq, { fn, at: this.now + Math.max(0, ms || 0), every });
      return this.seq;
    };
    const clear = id => { this.timers.delete(id); };
    this.globals = {
      setTimeout: (fn, ms) => set(fn, ms), clearTimeout: clear,
      setInterval: (fn, ms) => set(fn, ms, ms), clearInterval: clear,
    };
  }
  /** The TV froze the app: time passed, and every timer due by now runs late. */
  freeze(ms) { this.now += ms; }
  *steps(ms) {
    const end = this.now + ms;
    let still = 0;
    for (;;) {
      let id = 0, next = null;
      for (const [key, timer] of this.timers) if (timer.at <= end && (!next || timer.at < next.at)) [id, next] = [key, timer];
      const at = next ? next.at : end;
      if (at <= this.now && ++still > 1000) throw new Error("the page keeps scheduling itself without time passing");
      if (at > this.now) {
        still = 0;
        const gone = at - this.now;
        this.now = at;
        this.onAdvance(gone);
      }
      if (!next) return;
      if (!this.timers.has(id)) continue;
      if (next.every) next.at += next.every; else this.timers.delete(id);
      next.fn();
      yield;
    }
  }
  /** For code without promises. */
  run(ms) { for (const _ of this.steps(ms)); }
  async runAsync(ms) {
    await settle();
    for (const _ of this.steps(ms)) await settle();
    await settle();
  }
}

export const VIDEO = { index: 0, type: "VIDEO", extra_info: JSON.stringify({ fourCC: "HEVC", Width: "3840", Height: "1600", Bit_rate: "0" }) };
export const audio = (index, language, fourCC = "AC-3") =>
  ({ index, type: "AUDIO", extra_info: JSON.stringify({ language, channels: "6", sample_rate: "48000", bit_rate: "0", fourCC }) });

const ANY = ["NONE", "IDLE", "READY", "PLAYING", "PAUSED"];
const OPEN = ANY.slice(1);
const LIVE = ["PLAYING", "PAUSED"];

/**
 * webapis.avplay with Samsung's documented rules turned into errors. Any call a TV may refuse is
 * thrown *and* kept in `violations`, because the facade is allowed to survive one but not to make
 * one: a wrong state, a call during a pending prepare / seek / restore, a seek to the very start
 * or end. `opMs` is how long an operation takes. One that hangs never answers and never lets go,
 * except to a close.
 */
export class StrictAvplay {
  constructor(clock, media = {}) {
    this.clock = clock;
    this.media = {
      durationMs: 7_200_000, tracks: [VIDEO, audio(1, "eng"), audio(2, "jpn")], current: 1,
      prepare: "ok", seek: "ok", restore: "ok", opMs: 400, restoresTo: null, cropped: false, stalled: false,
      // Raw indexes setSelectTrack refuses, and how many track lists come without the picture.
      // `trackLists` scripts the first lists one by one; `restoredCurrent` is the track a restore
      // comes back with, and `mute` how many times AVPlay does not say which one plays.
      refuses: [], videoAfter: 0, trackLists: [], restoredCurrent: null, mute: 0, ...media,
    };
    this.state = "NONE";
    this.suspendedFrom = null;
    this.pending = null;
    this.pos = 0;
    this.url = null;
    this.listener = {};
    this.violations = [];
    this.forcedCloses = 0;
    this.calls = [];
    this.selected = null;
    this.displayMethod = null;
    this.silentSubtitle = false;
    this.tracks = [];
  }
  _call(name, states, ...args) {
    this.calls.push([name, ...args]);
    const wrong = this.pending ? `during ${this.pending.kind}`
      : this.suspendedFrom && !["restoreAsync", "close", "stop", "getState"].includes(name) ? "while suspended"
      : !this.suspendedFrom && !states.includes(this.state) ? `in ${this.state}` : null;
    if (!wrong) return;
    this.violations.push(`${name} ${wrong}`);
    throw Object.assign(new Error("PLAYER_ERROR_INVALID_STATE"), { name: "InvalidStateError" });
  }
  _async(kind, mode, ok, no, error, done) {
    if (mode === "throw") throw Object.assign(new Error(error), { name: "InvalidAccessError" });
    const op = this.pending = { kind, dead: mode === "hang" };
    if (op.dead) return;
    this.clock.globals.setTimeout(() => {
      if (this.pending !== op) return;
      this.pending = null;
      if (mode === "ok" && !op.dead) { done(); ok(); } else no({ name: "UnknownError", message: error });
    }, this.media.opMs);
  }
  /** An error on the listener. Whatever was pending cannot succeed after it, and may be closed. */
  raise(type) {
    if (this.pending && !/SEEK_FAILED/.test(type)) this.pending.dead = true;
    this.listener.onerror?.(type);
  }
  open(url) { this._call("open", ["NONE", "IDLE"], url); if (this.media.open === "throw") throw new Error("PLAYER_ERROR_INVALID_URI"); this.url = url; this.state = "IDLE"; this.pos = 0; this.tracks = this.media.tracks; }
  setListener(listener) { this._call("setListener", ANY); this.listener = listener; }
  setDisplayRect(...rect) { this._call("setDisplayRect", OPEN, ...rect); }
  setDisplayMethod(method) {
    this._call("setDisplayMethod", OPEN, method);
    const known = ["PLAYER_DISPLAY_MODE_LETTER_BOX", "PLAYER_DISPLAY_MODE_FULL_SCREEN", "PLAYER_DISPLAY_MODE_AUTO_ASPECT_RATIO"];
    if (!known.includes(method) && !this.media.cropped) throw Object.assign(new Error(method), { name: "TypeMismatchError" });
    this.displayMethod = method;
  }
  setSilentSubtitle(on) { this._call("setSilentSubtitle", OPEN, on); this.silentSubtitle = on; }
  prepareAsync(ok, no) {
    this._call("prepareAsync", ["IDLE"]);
    this._async("prepareAsync", this.media.prepare, ok, no, this.media.error ?? "PLAYER_ERROR_CONNECTION_FAILED", () => { this.state = "READY"; });
  }
  play() { this._call("play", ["READY", "PLAYING", "PAUSED"]); this.state = "PLAYING"; this.selected ??= this.media.current; }
  pause() { this._call("pause", LIVE); this.state = "PAUSED"; }
  _end(name) {
    // Closing over an operation that will never answer is the only way out of it.
    if (this.pending?.dead) { this.forcedCloses += 1; this.pending = null; }
    this._call(name, ANY);
    this.suspendedFrom = this.selected = null;
  }
  stop() { this._end("stop"); if (this.state !== "NONE") this.state = "IDLE"; }
  close() { this._end("close"); this.state = "NONE"; this.url = null; this.listener = {}; }
  seekTo(ms, ok, no) {
    this._call("seekTo", OPEN, ms);
    if (!(ms > 0 && ms < this.media.durationMs)) this.violations.push(`seekTo(${ms})`);
    this._async("seekTo", this.media.seek, ok, no, "PLAYER_ERROR_SEEK_FAILED", () => { this.pos = ms; });
  }
  getCurrentTime() { this._call("getCurrentTime", ANY); return Math.round(this.pos); }
  getDuration() { this._call("getDuration", ANY); return this.media.durationMs; }
  getState() { this._call("getState", ANY); return this.suspendedFrom ? "NONE" : this.state; }
  getTotalTrackInfo() { this._call("getTotalTrackInfo", LIVE); if (this.media.trackLists.length) return this.media.trackLists.shift(); return this.media.videoAfter-- > 0 ? this.tracks.filter(t => t.type !== "VIDEO") : this.tracks; }
  getCurrentStreamInfo() { this._call("getCurrentStreamInfo", ["READY", ...LIVE]); if (this.media.mute > 0) { this.media.mute -= 1; return []; } return this.tracks.filter(t => t.type === "VIDEO" || t.index === this.selected); }
  setSelectTrack(type, index) {
    this._call("setSelectTrack", ["PLAYING"], type, index);
    if (this.media.refuses.includes(index)) throw new Error("PLAYER_ERROR_INVALID_OPERATION");
    this.selected = index;
  }
  suspend() { this._call("suspend", LIVE); this.suspendedFrom = this.state; }
  restoreAsync(url, ms, prepareOnly, ok, no) {
    this._call("restoreAsync", ["NONE", "PLAYING", "PAUSED"], url, ms, prepareOnly);
    this._async("restoreAsync", this.media.restore, ok, no, "PLAYER_ERROR_CONNECTION_FAILED", () => {
      this.state = this.media.restoresTo ?? this.suspendedFrom;
      this.suspendedFrom = null;
      this.pos = ms;
      // Samsung does not say what else survives. Assume nothing does.
      this.displayMethod = null;
      this.silentSubtitle = false;
      this.selected = this.media.restoredCurrent ?? this.media.current;
    });
  }
  /** Time passes for whatever plays. */
  advance(ms) {
    if (this.state !== "PLAYING" || this.pending || this.suspendedFrom || this.media.stalled) return;
    this.pos += ms;
    if (this.pos < this.media.durationMs) return;
    this.pos = this.media.durationMs;
    this.media.stalled = true;
    this.listener.onstreamcompleted();
  }
}

/** js/avplay-video.js on a strict AVPlay. `events` logs what a page would hear. */
export function facade(media) {
  const clock = new Clock();
  const avplay = new StrictAvplay(clock, media);
  clock.onAdvance = ms => avplay.advance(ms);
  const context = vm.createContext({ ...clock.globals, console });
  vm.runInContext(read("tizen/js/avplay-video.js"), context);
  const doc = { hidden: false };
  const plane = { hidden: true };
  const video = new context.VelvetAvplayVideo(avplay, plane, doc);
  const events = [];
  for (const name of ["loadedmetadata", "playing", "waiting", "canplay", "seeked", "play", "pause", "ended", "error"]) {
    video.addEventListener(name, () => events.push(name));
  }
  const start = (url = "http://192.168.1.50:7420/a.mkv") => { video.src = url; video.load(); video.play(); };
  const hide = hidden => { doc.hidden = hidden; video.visibilityChanged(); };
  return { clock, avplay, video, events, plane, doc, start, hide };
}

const HASH = n => String(n).repeat(40);
const candidate = (n, score) => ({ id: "torz:" + n, info_hash: HASH(n), file_idx: 0, provider: "torbox", cached: true, score });
export const A = candidate("a", 9), B = candidate("b", 5);
export const MOVIE = "movie:7";
export const TV_AGENT = "Mozilla/5.0 (SMART-TV; LINUX; Tizen 5.5) AppleWebKit/537.36 (KHTML, like Gecko) 69.0.3497.106.1/5.5 TV Safari/537.36";

/** The shipped shell, player, Tizen platform and facade on one clock, with a scripted Brain. */
export function shell(media, { userAgent = TV_AGENT, webapis = {} } = {}) {
  const clock = new Clock();
  const avplay = new StrictAvplay(clock, media);
  clock.onAdvance = ms => avplay.advance(ms);
  const FakeDate = class extends Date {
    constructor(...a) { super(...(a.length ? a : [clock.now])); }
    static now() { return clock.now; }
  };
  const elements = {}, docListeners = {}, log = [];
  const document = { hidden: false, activeElement: null, addEventListener: (name, fn) => { docListeners[name] = fn; } };
  const element = (id, tagName = "DIV") => ({
    id, tagName, hidden: true, textContent: "", style: {}, dataset: {}, value: "", listeners: {}, played: 0,
    addEventListener(name, fn) { this.listeners[name] = fn; },
    setAttribute() {}, removeAttribute() {}, appendChild() {}, load() {}, pause() {},
    play() { this.played += 1; return Promise.resolve(); },
    canPlayType: () => "",
    focus() { document.activeElement = this; }, blur() { if (document.activeElement === this) document.activeElement = null; },
    click() { log.push("click " + id); },
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    parentNode: { insertBefore(node, before) { log.push(`insert ${node.id} before ${before.id}`); elements[node.id] = node; } },
  });
  document.body = element("body");
  document.createElement = tag => element("", tag.toUpperCase());
  document.getElementById = id => (elements[id] ??= element(id, /-(url|code|input)$/.test(id) ? "INPUT" : "DIV"));
  const registered = [], storage = new Map();
  const context = vm.createContext({
    ...clock.globals, VELVET_ABI: ABI, URL, Date: FakeDate, AbortController, console, document,
    navigator: { userAgent, language: "en-US" },
    window: { addEventListener() {} },
    localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v), removeItem: k => storage.delete(k) },
    requestAnimationFrame: () => 1,
    webapis: { avplay, ...webapis },
    tizen: {
      tvinputdevice: {
        registerKey(name) {
          if (name === "MediaTrackNext") throw new Error("InvalidValuesError");
          registered.push(name);
        },
      },
      application: { getCurrentApplication: () => ({ exit: () => log.push("exit") }) },
    },
  });
  if (webapis === null) delete context.webapis;
  for (const file of ["tizen/js/avplay-video", "tizen/js/platform", "web-shell/js/brain", "web-shell/js/player", "web-shell/js/source-rollback"]) {
    vm.runInContext(read(file + ".js"), context);
  }
  context.module = { exports: {} };
  vm.runInContext(read("web-shell/js/app.js").replace("module.exports = {", `
    applyFrameBlock = applySnapshots = setInputMode = function () {};
    module.exports = { state, handleWsEvent, executeCommand, diagnoseAndHandlePlaybackError, bindInput, cancelRollback, startDetailTrailer,
  `), context);
  const { state, ...api } = context.module.exports;
  const Platform = context.VelvetPlatform;

  const plays = [], releases = [], progress = [], outcomes = [], feeds = [], keys = [];
  const brain = state.brain = new context.VelvetBrain.BrainClient();
  Object.assign(brain, { baseUrl: "http://192.168.1.50:7420", connected: true, wsConnected: true });
  brain.setViewer("");
  const t = {
    ...api, state, brain, clock, avplay, Platform, plays, releases, progress, outcomes, feeds, keys, log, registered, storage,
    elements, document, docListeners,
    health: async () => ({ info: { wan: "online" } }),
    reply: () => ({}),
    toast: () => (elements.toast?.hidden === false ? elements.toast.textContent : null),
    run: ms => clock.runAsync(ms),
    key(keyCode, repeat = false) {
      let prevented = false;
      docListeners.keydown({ keyCode, repeat, preventDefault() { prevented = true; } });
      return prevented;
    },
    async hide(hidden) {
      document.hidden = hidden;
      docListeners.visibilitychange();
      await settle();
    },
    async pick(cand) {
      t.executeCommand({ cmd: "fetch_streams", media_id: MOVIE, over_video: true });
      await settle();
      t.executeCommand({ cmd: "play_stream", stream_id: cand.id, media_id: MOVIE, resolve_id: state.resolvedSources.resolveId });
      await settle();
    },
    async playA() {
      t.handleWsEvent({ type: "play_media", media_id: MOVIE });
      await settle();
      await t.run(8000);
    },
  };
  brain.probeHealth = () => t.health();
  brain.getHomeRaw = async () => "{}";
  brain.getDirectTracks = async () => ({});
  brain.resolveStreamsRaw = async () => JSON.stringify({ auto_play: A, candidates: [A, B] });
  brain.playStream = async req => {
    plays.push(req);
    const n = plays.length;
    return { url: `http://192.168.1.50:7420/${n}/${req.stream_id}.mkv`, playback_id: "pb-" + n, lease_id: "lease-" + n,
      stream_route: "brain_online", ...await t.reply(req, n) };
  };
  brain.releaseStream = async lease => { releases.push(lease); };
  brain.postProgress = async body => { progress.push(body); return { applied: true }; };
  brain.postPlaybackOutcome = async body => { outcomes.push(body.playback_id + ":" + body.result); };
  brain.sendWsEvent = () => {};
  state.deviceProfile = { device_id: "tv-samsung" };
  state.core = {
    abi: ABI, u32: () => 0, dpad: code => keys.push(code), seekInput: dir => keys.push("seek" + dir), setPlaybackMeta() {}, setPlaybackClock() {},
    feed: (kind, raw) => feeds.push([kind, raw]),
  };
  if (webapis !== null) {
    t.video = Platform.createVideo(document.getElementById("starfish-video"));
    t.player = state.player = new context.VelvetStarfishPlayer({
      video: t.video, brain, core: state.core,
      onStateChange(st) {
        if (st.yielded) api.cancelRollback();
        if (st.active !== undefined) Platform.showVideo(t.video, !!st.active);
      },
      onPlaybackError: info => api.diagnoseAndHandlePlaybackError(info),
    });
  }
  document.getElementById("setup-overlay").hidden = true;
  return t;
}
