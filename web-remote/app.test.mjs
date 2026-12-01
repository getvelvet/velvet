import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");

function loadRemoteHelpers({ fetchImpl } = {}) {
  const source = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  const noopEl = () => {
    const attrs = new Map();
    const listeners = new Map();
    return {
      addEventListener(type, handler) { listeners.set(type, handler); },
      dispatch(type, event = {}) { listeners.get(type)?.(event); },
      setAttribute(name, value) { attrs.set(name, String(value)); },
      getAttribute(name) { return attrs.get(name) ?? null; },
      removeAttribute(name) { attrs.delete(name); },
      classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
      children: [],
      style: { setProperty() {}, removeProperty() {} },
      dataset: {},
      querySelector() { return noopEl(); },
      querySelectorAll() { return []; },
      append() {},
      replaceChildren() {},
      focus() {},
      blur() {},
      showModal() {},
      close() {},
      value: "",
      textContent: "",
      hidden: false,
      disabled: false,
    };
  };
  const elements = new Map();
  const elementById = (id) => {
    if (!elements.has(id)) elements.set(id, noopEl());
    return elements.get(id);
  };
  let socket;
  class WebSocket {
    static OPEN = 1;
    readyState = WebSocket.OPEN;
    sent = [];
    listeners = new Map();
    constructor() { socket = this; }
    addEventListener(type, handler) { this.listeners.set(type, handler); }
    send(data) { this.sent.push(JSON.parse(data)); }
    receive(event) { this.listeners.get("message")({ data: JSON.stringify(event) }); }
  }
  let exported = null;
  const storage = new Map();
  const sandbox = {
    URL,
    URLSearchParams,
    WebSocket,
    AbortController,
    performance,
    Intl,
    Map,
    Set,
    Date,
    Math,
    JSON,
    Promise,
    Error,
    RegExp,
    Number,
    String,
    Array,
    Object,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    console,
    fetch: fetchImpl || (async () => ({ ok: false, status: 500, json: async () => ({}) })),
    document: {
      getElementById: elementById,
      querySelector: () => noopEl(),
      querySelectorAll: () => [],
      createElement: () => noopEl(),
      createElementNS: () => noopEl(),
      addEventListener() {},
      visibilityState: "visible",
    },
    window: {
      addEventListener() {},
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      location: { href: "http://127.0.0.1:7420/remote", pathname: "/remote", search: "", hash: "", origin: "http://127.0.0.1:7420", protocol: "http:", host: "127.0.0.1:7420" },
      history: { replaceState() {} },
    },
    location: { href: "http://127.0.0.1:7420/remote", pathname: "/remote", search: "", hash: "", origin: "http://127.0.0.1:7420", protocol: "http:", host: "127.0.0.1:7420" },
    history: { replaceState() {} },
    navigator: { vibrate() {} },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    },
    sessionStorage: {
      getItem: () => null,
      setItem() {},
      removeItem() {},
    },
    __VELVET_TEST_HOOK__: (api) => { exported = api; },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(source, sandbox, { filename: "web-remote/app.js" });
  assert.ok(exported, "app.js did not invoke __VELVET_TEST_HOOK__");
  return { api: exported, storage, elementById, get socket() { return socket; } };
}

test("parseLocationIntent extracts fragment setup tokens and scrubs legacy query tokens", () => {
  const { api } = loadRemoteHelpers();

  const frag = api.parseLocationIntent("/remote", "", "#setup?token=abc123&tab=diagnostics");
  assert.equal(frag.openSetup, true);
  assert.equal(frag.initialTab, "diagnostics");
  assert.equal(frag.setupToken, "abc123");
  assert.equal(frag.rejectedQueryToken, false);
  assert.equal(frag.cleanUrl, "/remote#setup?tab=diagnostics");
  assert.equal(frag.shouldReplace, true);

  // Legacy ?setup_token= must NEVER be accepted as a credential, and must be scrubbed.
  const legacy = api.parseLocationIntent("/remote", "?setup_token=leaked&foo=1", "");
  assert.equal(legacy.setupToken, null);
  assert.equal(legacy.rejectedQueryToken, true);
  assert.equal(legacy.openSetup, true);
  assert.equal(legacy.cleanUrl, "/remote?foo=1");
  assert.equal(legacy.shouldReplace, true);

  // Pair fragment
  const pair = api.parseLocationIntent("/remote", "", "#pair=482913");
  assert.equal(pair.pairCode, "482913");
  assert.equal(pair.cleanUrl, "/remote");
  assert.equal(pair.shouldReplace, true);
});

test("safeExternalUrl allows only http/https and rejects script/file schemes", () => {
  const { api } = loadRemoteHelpers();
  assert.deepEqual({ ...api.safeExternalUrl("https://www.themoviedb.org/movie/693134/") }, {
    href: "https://www.themoviedb.org/movie/693134/",
    display: "www.themoviedb.org/movie/693134",
  });
  assert.equal(api.safeExternalUrl("javascript:alert(1)"), null);
  assert.equal(api.safeExternalUrl("file:///etc/passwd"), null);
  assert.equal(api.safeExternalUrl("data:text/html,hi"), null);
  assert.equal(api.safeExternalUrl(""), null);
});

test("clock formats minutes and hours cleanly", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.clock(0), "0:00");
  assert.equal(api.clock(65), "1:05");
  assert.equal(api.clock(3661), "1:01:01");
  assert.equal(api.clock(-10), "0:00");
});

test("exchangePairCode validates 6-digit codes and stores bearer token on success", async () => {
  let calledWith = null;
  const { api, storage } = loadRemoteHelpers({
    fetchImpl: async (url, init) => {
      calledWith = { url, body: JSON.parse(init.body) };
      return { ok: true, status: 200, json: async () => ({ token: "tok-999" }) };
    },
  });

  const bad = await api.exchangePairCode("123");
  assert.equal(bad.ok, false);
  assert.equal(calledWith, null);

  const ok = await api.exchangePairCode("482-913");
  assert.equal(ok.ok, true);
  assert.equal(calledWith.url, "/api/v1/pairing/exchange");
  assert.equal(calledWith.body.code, "482913");
  assert.equal(calledWith.body.role, "remote");
  assert.equal(storage.get("velvet.token"), "tok-999");
});

test("shared velvet-proto contract fixtures satisfy web-remote wire expectations", () => {
  const events = JSON.parse(
    fs.readFileSync(path.join(ROOT, "testdata/contract/remote_events.json"), "utf8"),
  );
  const byType = (type) => events.find((event) => event.type === type);
  assert.equal(byType("dpad").action, "long_select");
  assert.equal(byType("playback_control").action, "seek");
  assert.equal(byType("device_state").now_playing.media_id, "movie:693134");
  assert.equal(byType("device_state").telemetry.audio_output, "optical_spdif");
  assert.equal(byType("device_list").devices[0].device_id, "tv-1");

  const pairing = JSON.parse(
    fs.readFileSync(path.join(ROOT, "testdata/contract/pairing.json"), "utf8"),
  );
  assert.match(pairing.pair_code, /^\d{6}$/);
  assert.ok(pairing.remote_url.endsWith("/remote"));
});

function skipFixture() {
  const events = JSON.parse(fs.readFileSync(path.join(ROOT, "testdata/contract/remote_events.json"), "utf8"));
  const command = events.find((e) => e.type === "skip_segment");
  const snapshot = events.find((e) => e.type === "device_list" && e.devices[0].now_playing?.skip_offer);
  return { command, device: snapshot.devices[0] };
}

function reportPlayback(remote, device, playing) {
  remote.socket.receive({
    type: "device_list",
    devices: [{ ...device, now_playing: playing ? { ...playing, paused: true } : null }],
  });
}

test("skip and undo use the contextual slot and send the offered IDs to the selected TV", async () => {
  const remote = loadRemoteHelpers();
  await remote.api.connect();
  const { command, device } = skipFixture();
  const skip = remote.elementById("skip-segment");
  const next = remote.elementById("next-episode");
  const label = remote.elementById("skip-segment-label");
  const icon = remote.elementById("skip-segment-icon");
  const withNext = { ...device.now_playing, next_episode: "S1 E2" };

  reportPlayback(remote, device, withNext);
  assert.equal(skip.hidden, false);
  assert.equal(next.hidden, true);
  assert.equal(label.textContent, "Watch intro");
  assert.equal(icon.getAttribute("href"), "#i-rewind-segment");
  skip.dispatch("click");
  assert.deepEqual(remote.socket.sent, [command]);

  reportPlayback(remote, device, {
    ...withNext,
    skip_offer: { ...withNext.skip_offer, label: "Skip recap", kind: "recap", offer_id: "recap-1", is_undo: false },
  });
  assert.equal(label.textContent, "Skip recap");
  assert.equal(icon.getAttribute("href"), "#i-skip-segment");
  skip.dispatch("click");
  assert.deepEqual(remote.socket.sent.at(-1), { ...command, offer_id: "recap-1" });

  reportPlayback(remote, device, {
    ...withNext,
    skip_offer: { ...withNext.skip_offer, label: "Skip opening", kind: "intro", offer_id: "op-1", is_undo: false },
  });
  assert.equal(label.textContent, "Skip opening");
  assert.equal(icon.getAttribute("href"), "#i-skip-segment");

  reportPlayback(remote, device, {
    ...withNext,
    skip_offer: { ...withNext.skip_offer, label: "Skip credits", kind: "credits", offer_id: "ed-1", is_undo: false },
  });
  assert.equal(label.textContent, "Skip credits");
  assert.equal(icon.getAttribute("href"), "#i-skip-segment");

  reportPlayback(remote, device, { ...withNext, skip_offer: null });
  assert.equal(skip.hidden, true);
  assert.equal(label.textContent, "");
  assert.equal(next.hidden, false);
  skip.dispatch("click");
  assert.equal(remote.socket.sent.length, 2);

  reportPlayback(remote, device, null);
  assert.equal(skip.hidden, true);
  assert.equal(next.hidden, true);
});

test("optimistic seek ignores late position ticks but accepts changed and cleared offers", async () => {
  const remote = loadRemoteHelpers();
  await remote.api.connect();
  const { device } = skipFixture();
  const playing = device.now_playing;
  const scrub = remote.elementById("scrub");
  const skip = remote.elementById("skip-segment");
  reportPlayback(remote, device, playing);

  scrub.value = "120";
  scrub.dispatch("change");
  assert.equal(remote.socket.sent.at(-1).seek_secs, 120);
  reportPlayback(remote, device, { ...playing, skip_offer: { ...playing.skip_offer } });
  assert.equal(remote.elementById("time-position").textContent, "2:00");

  reportPlayback(remote, device, {
    ...playing,
    skip_offer: { ...playing.skip_offer, label: "Skip intro", is_undo: false },
  });
  assert.equal(remote.elementById("skip-segment-label").textContent, "Skip intro");
  assert.equal(remote.elementById("time-position").textContent, "0:58");

  scrub.value = "120";
  scrub.dispatch("change");
  reportPlayback(remote, device, { ...playing, skip_offer: undefined });
  assert.equal(skip.hidden, true);
  assert.equal(remote.elementById("time-position").textContent, "0:58");
});

test("optimistic seek accepts a new playback ID inside the skip offer", async () => {
  const remote = loadRemoteHelpers();
  await remote.api.connect();
  const { device, command } = skipFixture();
  const playing = device.now_playing;
  reportPlayback(remote, device, playing);
  const scrub = remote.elementById("scrub");
  scrub.value = "120";
  scrub.dispatch("change");

  reportPlayback(remote, device, {
    ...playing,
    skip_offer: { ...playing.skip_offer, playback_id: "new-playback" },
  });
  remote.elementById("skip-segment").dispatch("click");
  assert.deepEqual(remote.socket.sent.at(-1), { ...command, playback_id: "new-playback" });
});

test("optimistic seek accepts a new playback ID on the same episode", async () => {
  const remote = loadRemoteHelpers();
  await remote.api.connect();
  const { device } = skipFixture();
  const playing = { ...device.now_playing, skip_offer: undefined, playback_id: "old-playback" };
  reportPlayback(remote, device, playing);
  const scrub = remote.elementById("scrub");
  scrub.value = "120";
  scrub.dispatch("change");

  reportPlayback(remote, device, { ...playing, position_secs: 0, playback_id: "new-playback" });
  assert.equal(remote.elementById("time-position").textContent, "0:00");
});
