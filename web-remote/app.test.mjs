import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { brotliDecompressSync } from "node:zlib";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const APP_SCRIPT = new vm.Script(
  fs.readFileSync(path.join(HERE, "app.js"), "utf8"),
  { filename: "web-remote/app.js" },
);

/**
 * `dom: true` gives elements a tiny live tree: children, `contains`, focus
 * (`document.activeElement`, lost when a focused node's parent is replaced,
 * as in a browser), stable `querySelector` children, and dialogs that open
 * and close (firing `close` on a later task).
 */
function loadRemoteHelpers({ fetchImpl, href = "http://127.0.0.1:7420/remote", dom = false, navigator: nav = {}, globals = {}, preset = {} } = {}) {
  let documentObj = null;
  const noopEl = () => {
    const attrs = new Map();
    const listeners = new Map();
    const el = {
      addEventListener(type, handler) { listeners.set(type, handler); },
      dispatch(type, event = {}) { listeners.get(type)?.(event); },
      setAttribute(name, value) { attrs.set(name, String(value)); },
      getAttribute(name) { return attrs.get(name) ?? null; },
      removeAttribute(name) { attrs.delete(name); },
      classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
      children: [],
      get childElementCount() { return this.children.length; },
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
    if (dom) {
      const selected = new Map();
      Object.assign(el, {
        parent: null,
        children: [],
        open: false,
        scrollTop: 0,
        contains(node) {
          for (let n = node; n; n = n.parent) if (n === el) return true;
          return false;
        },
        append(...nodes) {
          for (const n of nodes) {
            n.parent = el;
            el.children.push(n);
          }
        },
        remove() {
          if (!el.parent) return;
          const idx = el.parent.children.indexOf(el);
          if (idx >= 0) el.parent.children.splice(idx, 1);
          el.parent = null;
        },
        get nextElementSibling() {
          if (!el.parent) return null;
          const idx = el.parent.children.indexOf(el);
          return idx >= 0 ? (el.parent.children[idx + 1] ?? null) : null;
        },
        after(...nodes) {
          if (!el.parent) return;
          const parent = el.parent;
          for (const n of nodes) n.remove?.();
          const idx = parent.children.indexOf(el);
          if (idx < 0) return;
          for (const n of nodes) n.parent = parent;
          parent.children.splice(idx + 1, 0, ...nodes);
        },
        prepend(...nodes) {
          for (const n of nodes) n.parent = el;
          el.children.unshift(...nodes);
        },
        replaceChildren(...nodes) {
          const active = documentObj.activeElement;
          if (active && active !== el && el.contains(active)) documentObj.activeElement = null;
          for (const n of el.children) n.parent = null;
          el.children = [];
          el.append(...nodes);
        },
        focus() { documentObj.activeElement = el; },
        querySelector(selector) {
          if (!selected.has(selector)) selected.set(selector, noopEl());
          return selected.get(selector);
        },
        showModal() { el.open = true; },
        close() {
          if (!el.open) return;
          el.open = false;
          setTimeout(() => listeners.get("close")?.({}), 0);
        },
      });
      Object.defineProperty(el, "childNodes", { get: () => el.children });
    }
    return el;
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
  const storage = new Map(Object.entries(preset));
  const docListeners = new Map();
  const parsedHref = new URL(href);
  const locationObj = {
    href: parsedHref.href,
    pathname: parsedHref.pathname,
    search: parsedHref.search,
    hash: parsedHref.hash,
    origin: parsedHref.origin,
    protocol: parsedHref.protocol,
    host: parsedHref.host,
  };
  const replacedUrls = [];
  const historyObj = { replaceState(_state, _title, url) { replacedUrls.push(url); } };
  const sandbox = {
    URL,
    URLSearchParams,
    WebSocket,
    AbortController,
    AbortSignal: {
      abort: (...args) => AbortSignal.abort(...args),
      any: (...args) => AbortSignal.any(...args),
      timeout(ms) {
        const controller = new AbortController();
        const timer = setTimeout(() => {
          controller.abort(new DOMException("The operation was aborted due to timeout", "TimeoutError"));
        }, ms);
        timer.unref?.();
        return controller.signal;
      },
    },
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
    // Unref sandbox timers so background toast/poll/backoff timers never hold the test runner open.
    setTimeout: (...args) => {
      const timer = setTimeout(...args);
      timer.unref?.();
      return timer;
    },
    clearTimeout,
    // Periodic work (progress reports) must never keep a failed test file alive.
    setInterval: (...args) => {
      const timer = setInterval(...args);
      timer.unref?.();
      return timer;
    },
    clearInterval,
    console,
    fetch: fetchImpl || (async () => ({ ok: false, status: 500, json: async () => ({}) })),
    document: documentObj = {
      activeElement: null,
      documentElement: noopEl(),
      getElementById: elementById,
      querySelector: () => noopEl(),
      querySelectorAll: () => [],
      createElement: () => noopEl(),
      createElementNS: () => noopEl(),
      createTextNode: (text) => ({ textContent: String(text) }),
      addEventListener(type, handler) {
        if (!docListeners.has(type)) docListeners.set(type, []);
        docListeners.get(type).push(handler);
      },
      visibilityState: "visible",
    },
    window: {
      addEventListener() {},
      matchMedia: () => ({ matches: false, addEventListener() {} }),
      location: locationObj,
      history: historyObj,
    },
    location: locationObj,
    history: historyObj,
    navigator: { vibrate() {}, ...nav },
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
    ...globals,
  };
  sandbox.globalThis = sandbox;
  APP_SCRIPT.runInNewContext(sandbox);
  assert.ok(exported, "app.js did not invoke __VELVET_TEST_HOOK__");
  const documentDispatch = (type, event = {}) => {
    for (const handler of docListeners.get(type) || []) handler(event);
  };
  return { api: exported, storage, elementById, replacedUrls, sandbox, documentDispatch, get socket() { return socket; }, focused: () => documentObj.activeElement };
}

test("setup offers the provider pack when either plugin role is missing", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.needsProviderPack(null), false);
  assert.equal(api.needsProviderPack({ slots: [] }), false);
  assert.equal(api.needsProviderPack({ scraper_plugin_installed: true, debrid_plugin_installed: true }), false);
  assert.equal(api.needsProviderPack({ scraper_plugin_installed: true, debrid_plugin_installed: false }), true);
  assert.equal(api.needsProviderPack({ scraper_plugin_installed: false, debrid_plugin_installed: true }), true);
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const hint = html.match(/<p[^>]+id="setup-provider-pack"[^>]*hidden[^>]*>([\s\S]*?)<\/p>/)?.[1];
  assert.match(hint, /velvet-brain plugin install &lt;pack\.tar\.gz&gt;/);
  assert.match(hint, /custom Stremio addon under Stream Sources/);
});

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

test("brainUpdateNotice surfaces only a Brain-confirmed newer release with a safe link", () => {
  const { api } = loadRemoteHelpers();
  const plain = (v) => (v ? { ...v, release: v.release ? { ...v.release } : null } : v);
  const update = {
    current_version: "0.2.0",
    latest_version: "9.9.0",
    update_available: true,
    status: "ok",
    release_url: "https://github.com/getvelvet/velvet/releases/tag/v9.9.0",
    checked_at: "2026-12-01T00:00:00Z",
    enabled: true,
    install_kind: "tarball",
  };
  assert.deepEqual(plain(api.brainUpdateNotice(update)), {
    latest: "9.9.0",
    release: { href: update.release_url, display: "github.com/getvelvet/velvet/releases/tag/v9.9.0" },
    command: "velvet-brain update",
  });

  // Silent: older brains (no field), pending, disabled, up to date, uncomparable, junk versions.
  for (const quiet of [
    undefined,
    null,
    { current_version: "0.2.0", update_available: false, status: "pending", enabled: true, install_kind: "tarball" },
    { current_version: "0.2.0", update_available: false, status: "disabled", enabled: false, install_kind: "tarball" },
    { ...update, update_available: false },
    { ...update, update_available: "true" },
    { ...update, latest_version: undefined },
    { ...update, latest_version: "v0.2.0" },
    { ...update, latest_version: "9.9.0 <img src=x>" },
  ]) {
    assert.equal(api.brainUpdateNotice(quiet), null);
  }

  // A non-http(s) release link is dropped, but the notice and copyable command remain.
  const noLink = api.brainUpdateNotice({ ...update, release_url: "javascript:alert(1)" });
  assert.equal(noLink.release, null);
  assert.equal(noLink.latest, "9.9.0");
  assert.equal(noLink.command, "velvet-brain update");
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

// ---------- The Throw & Phone Remote 2.0 ----------

const plain = (value) => JSON.parse(JSON.stringify(value));

test("looksLikeThrowInput routes links and IMDb ids, not plain titles", () => {
  const { api } = loadRemoteHelpers();
  for (const yes of [
    "https://www.imdb.com/title/tt15239678/",
    "tt0111161",
    "Watch this tt15239678 tonight",
    "imdb.com/title/tt0111161",
    "letterboxd.com/film/the-substance-2024/",
    "check (themoviedb.org/tv/1399) out",
    "https://boxd.it/abc1",
    "https://example.com/anything",
  ]) assert.equal(api.looksLikeThrowInput(yes), true, yes);
  for (const no of ["", "   ", "dune", "the matrix 1999", "att0111161x", "tt12", null, 42, "x".repeat(2049)]) {
    assert.equal(api.looksLikeThrowInput(no), false, String(no).slice(0, 30));
  }
});

test("share-target params become throw input and are scrubbed without touching the setup fragment", () => {
  const { api } = loadRemoteHelpers();
  const shared = api.parseLocationIntent(
    "/remote",
    "?title=Dune&text=Watch%20this&url=https%3A%2F%2Fwww.imdb.com%2Ftitle%2Ftt15239678%2F&keep=1",
    "",
  );
  // Ordered url, text, title so the link leads what the brain tokenizes.
  assert.equal(shared.throwInput, "https://www.imdb.com/title/tt15239678/ Watch this Dune");
  assert.equal(shared.cleanUrl, "/remote?keep=1");
  assert.equal(shared.shouldReplace, true);
  assert.equal(shared.openSetup, false);

  const thrown = api.parseLocationIntent("/remote", "?throw=tt0111161", "#setup?token=secret");
  assert.equal(thrown.throwInput, "tt0111161");
  assert.equal(thrown.setupToken, "secret");
  // The fragment token is extracted and scrubbed by the existing path; the share
  // strip never leaks it into the query or the throw input.
  assert.equal(thrown.cleanUrl, "/remote#setup");
  assert.ok(!thrown.throwInput.includes("secret"));

  const dupes = api.parseLocationIntent("/remote", "?text=tt0111161&url=tt0111161", "");
  assert.equal(dupes.throwInput, "tt0111161");

  const controls = api.parseLocationIntent("/remote", `?url=${encodeURIComponent("tt0111161\u0000\u001b[31m\n")}`, "");
  assert.equal(controls.throwInput, "tt0111161 [31m");

  const long = api.parseLocationIntent("/remote", `?text=${"a".repeat(5000)}`, "");
  assert.equal(long.throwInput.length, 2048);

  const empty = api.parseLocationIntent("/remote", "?text=%20%20", "");
  assert.equal(empty.throwInput, null);
  assert.equal(empty.cleanUrl, "/remote");

  // A legacy query token is still refused even when it rides along with a share.
  const legacy = api.parseLocationIntent("/remote", "?setup_token=leak&url=tt0111161", "");
  assert.equal(legacy.setupToken, null);
  assert.equal(legacy.rejectedQueryToken, true);
  assert.equal(legacy.cleanUrl, "/remote");
});

test("a shared link opens the Throw sheet prefilled and scrubs the address bar", async () => {
  const calls = [];
  const fetchImpl = async (url, init) => {
    calls.push({ url, init });
    return { ok: true, status: 200, headers: { get: () => "application/json" }, json: async () => ({ recognized: false, note: "That link points to a page Velvet can't read." }) };
  };
  const remote = loadRemoteHelpers({ dom: true, fetchImpl, href: "http://127.0.0.1:7420/remote?url=https%3A%2F%2Fboxd.it%2Fabc1" });
  const intent = await remote.api.applyLocationIntent();
  assert.equal(intent.throwInput, "https://boxd.it/abc1");
  assert.deepEqual(remote.replacedUrls, ["/remote"]);
  assert.equal(remote.api.searchValue, "https://boxd.it/abc1");
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [] });
  await new Promise((resolve) => setTimeout(resolve, 20));
  const resolve = calls.find((c) => c.url === "/api/v1/throw/resolve");
  assert.ok(resolve, "throw resolve was not called");
  assert.equal(resolve.init.method, "POST");
  assert.deepEqual(JSON.parse(resolve.init.body), { input: "https://boxd.it/abc1" });
  assert.equal(resolve.init.headers["Content-Type"], "application/json");
  assert.equal(resolve.init.headers["X-Velvet-Profile"], "household");
  assert.equal(resolve.init.headers["X-Velvet-Device"], undefined);
  assert.ok(!Object.keys(resolve.init.headers).some((h) => /setup/i.test(h)), "setup token must not ride on throw");
  assert.equal(remote.elementById("throw-card").dataset.state, "note");
});

test("throwView keeps only known sources and well-formed titles", () => {
  const { api } = loadRemoteHelpers();
  const view = plain(api.throwView({
    recognized: true,
    source: "tmdb",
    primary: { media_id: "series:1399", title: "Game of Thrones", kind: "series", year: 2011 },
    season: 2,
    episode: 5,
    candidates: [
      { media_id: "series:1399", title: "dupe" },
      { media_id: "movie:1", title: "Other", kind: "movie" },
      { title: "no id" },
      { media_id: "x".repeat(300), title: "too long" },
    ],
    note: "n".repeat(500),
  }));
  assert.equal(view.sourceLabel, "TMDb");
  assert.equal(view.primary.mediaId, "series:1399");
  assert.equal(view.season, 2);
  assert.equal(view.episode, 5);
  assert.deepEqual(view.candidates.map((c) => c.mediaId), ["movie:1"]);
  assert.equal(view.note.length, 280);

  const hostile = plain(api.throwView({
    recognized: "yes",
    source: "__proto__",
    primary: { media_id: "movie:2", title: "<img src=x onerror=alert(1)>", kind: "constructor" },
    season: -1,
    episode: 70000,
    candidates: "nope",
  }));
  assert.equal(hostile.recognized, false);
  assert.equal(hostile.source, null);
  assert.equal(hostile.primary.kind, "movie");
  // Titles are rendered with textContent; the view keeps them verbatim as text.
  assert.equal(hostile.primary.title, "<img src=x onerror=alert(1)>");
  assert.equal(hostile.season, null);
  assert.equal(hostile.episode, null);
  assert.deepEqual(hostile.candidates, []);

  assert.equal(api.throwView({ season: 1, episode: 2 }).season, null, "no episode without a title");
});

test("playFields sends season and episode only as a valid pair", () => {
  const { api } = loadRemoteHelpers();
  assert.deepEqual(plain(api.playFields({ mediaId: "series:1", season: 2, episode: 5 })), { media_id: "series:1", season: 2, episode: 5, stream_id: null });
  assert.deepEqual(plain(api.playFields({ mediaId: "series:1", season: 0, episode: 3 })), { media_id: "series:1", season: 0, episode: 3, stream_id: null });
  assert.deepEqual(plain(api.playFields({ mediaId: "series:1", season: 2 })), { media_id: "series:1", season: null, episode: null, stream_id: null });
  assert.deepEqual(plain(api.playFields({ mediaId: "series:1", season: 1, episode: 0 })), { media_id: "series:1", season: null, episode: null, stream_id: null });
  assert.deepEqual(plain(api.playFields({ mediaId: "series:1", season: 1, episode: 70000 })), { media_id: "series:1", season: null, episode: null, stream_id: null });
  assert.equal(api.playFields({ mediaId: "movie:1", streamId: "s-1" }).stream_id, "s-1");
  assert.equal(api.playFields({ mediaId: 5 }).media_id, "");
  assert.equal(api.formatEpisodeTag(2, 5), "S02 · E05");
  assert.equal(api.formatEpisodeTag(0, null), "Specials");
});

test("addon sample lines keep the brain’s advice and explain skipped streams", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.addonSampleLine({}), null);
  assert.equal(api.addonSampleLine({ sample_streams: 0, sample_torrents: 0 }), "Sample search: 0 streams · 0 torrents");
  for (const [key, reason, warning] of [
    ["nzb_only", "NZB only", "In AIOStreams, use the AIOStreams service instead of NNTP."],
    ["base_url_mismatch", "on a different host", "Add the addon to Velvet under the address AIOStreams itself uses (its BASE_URL)."],
    ["login", "with a login", "Turn on AIOStreams' proxy for that service, so AIOStreams serves it."],
  ]) {
    const line = api.addonSampleLine({ sample_streams: 2, sample_links: 1, [`sample_${key}`]: 1, warning });
    assert.equal(line, `Sample search: 2 streams · 1 debrid link · 1 ${reason}. ${warning}`);
  }
  assert.equal(api.addonSampleLine({ sample_streams: 3, sample_no_size: 1, sample_unreachable: 2, sample_login: 0 }),
    "Sample search: 3 streams · 1 without a size · 2 unreachable");
});

test("stremio:// manifest links normalize to https and nothing else changes", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.normalizeAddonUrl("stremio://torrentio.strem.fun/manifest.json"), "https://torrentio.strem.fun/manifest.json");
  assert.equal(api.normalizeAddonUrl("  STREMIO://addon.example/abc/manifest.json "), "https://addon.example/abc/manifest.json");
  assert.equal(api.normalizeAddonUrl("https://addon.example/manifest.json"), "https://addon.example/manifest.json");
  assert.equal(api.normalizeAddonUrl("stremio:///etc/passwd"), "stremio:///etc/passwd");
  assert.equal(api.normalizeAddonUrl("javascript:alert(1)"), "javascript:alert(1)");
  assert.equal(api.normalizeAddonUrl(null), "");
  // Normalized output still goes through the same http(s)-only guard.
  assert.equal(api.safeExternalUrl(api.normalizeAddonUrl("stremio://addon.example/manifest.json")).href, "https://addon.example/manifest.json");
});

test("shelfGroupsFor builds Browse shelves from discovery catalogs", () => {
  const { api } = loadRemoteHelpers();
  const cats = [
    { id: "trending_movies", label: "Trending", section: "movies", group: "trending" },
    { id: "studio:movie:420|Marvel", label: "Marvel", section: "movies", group: "studio" },
    { id: "genre:movie:878", label: "Sci-Fi", section: "movies", group: "genre" },
    { id: "network:tv:213|Netflix", label: "Netflix", section: "tv", group: "network" },
    { id: "lens:on_air", label: "On Air", section: "anime", group: "season" },
    { id: "lens:season:2026:fall", label: "Fall 2026", section: "anime", group: "season" },
    { id: "lens:studio:MAPPA", label: "MAPPA", section: "anime", group: "studio" },
    { id: "", label: "blank", section: "movies", group: "genre" },
  ];
  const movies = plain(api.shelfGroupsFor("movies", cats));
  assert.deepEqual(movies.map((g) => g.key), ["trending", "studio", "genre"]);
  assert.equal(movies[0].feed, "trending_movies");
  assert.equal(movies[1].defaultChip, "studio:movie:420|Marvel");

  const tv = plain(api.shelfGroupsFor("tv", cats));
  assert.deepEqual(tv.map((g) => g.key), ["trending", "network"]);

  const anime = plain(api.shelfGroupsFor("anime", cats));
  assert.deepEqual(anime.map((g) => g.key), ["season", "trending", "studio"]);
  assert.equal(anime[0].label, "This Season");
  assert.equal(anime[0].defaultChip, "lens:season:2026:fall");

  assert.deepEqual(plain(api.shelfGroupsFor("bogus", cats)), []);
  assert.deepEqual(plain(api.shelfGroupsFor("movies", null)).map((g) => g.key), ["trending"]);
});

test("Title Detail seasons, units and print requests match the TV's own play semantics", () => {
  const { api } = loadRemoteHelpers();
  const pills = plain(api.seasonPillsFromSeries({ seasons: [
    { season_number: 0, name: "Specials", episode_count: 3 },
    { season_number: 1, name: "Season 1", episode_count: 10 },
    { season_number: 2, name: "The Long Night", episode_count: 8 },
    { season_number: 3, episode_count: 0 },
  ] }));
  assert.deepEqual(pills.map((p) => p.label), ["Season 1", "The Long Night", "Specials"]);

  const parts = plain(api.seasonPillsFromWork({ spine: [
    { work_id: 7, media_id: "al:154587", label: "Season 1", episode_count: 28 },
    { work_id: 8, entity_kind: "movie", title: "The Movie" },
    { work_id: 0, label: "bad" },
  ] }));
  assert.equal(parts.length, 2);
  assert.equal(parts[1].mediaId, "work:8");
  assert.equal(parts[1].kind, "movie");

  const ep = plain(api.episodeFromUnit({ unit: 12, title: "Ep" }, parts[0]));
  assert.deepEqual(ep.target, { mediaId: "al:154587", season: 1, episode: 12, kind: "anime", workId: 7, unit: 12 });
  const film = plain(api.episodeFromUnit({ unit: 1 }, parts[1]));
  assert.equal(film.target.season, null);
  assert.equal(film.target.episode, null);
  assert.equal(api.episodeFromUnit({ unit: 0 }, parts[0]), null);

  const anime = { title: "Frieren", year: 2023, kind: "anime" };
  const nativeBody = plain(api.streamResolveBody(anime, ep.target, null, "tv-1"));
  assert.equal(nativeBody.work_id, 7);
  assert.equal(nativeBody.unit, 12);
  assert.equal(nativeBody.season, 1);
  assert.equal(nativeBody.episode, 12);
  assert.equal(nativeBody.kind, "anime");
  assert.equal(nativeBody.ids.tmdb, null);
  assert.equal(nativeBody.device_id, "tv-1");

  const filmBody = plain(api.streamResolveBody(anime, film.target, null, null));
  assert.equal(filmBody.kind, "movie");
  assert.equal(filmBody.season, null);
  assert.equal(filmBody.episode, null);
  assert.ok(!("unit" in filmBody));

  const series = { title: "GoT", year: 2011, kind: "series" };
  const tmdbBody = plain(api.streamResolveBody(series, { mediaId: "series:1399", season: 2, episode: 5, kind: "series" }, null, null));
  assert.deepEqual(tmdbBody.ids, { tmdb: 1399, imdb: null, trakt: null });
  assert.equal(tmdbBody.season, 2);
  assert.equal(tmdbBody.episode, 5);
  assert.ok(!("work_id" in tmdbBody));
});

test("printBadges and readinessSteps summarize prints and setup", () => {
  const { api } = loadRemoteHelpers();
  assert.deepEqual(plain(api.printBadges({
    parsed: { resolution: 2160, hdr: "DV", is_remux: true, audio: "TRUEHD", channels: "7.1" },
    optical_badge: "optical_native",
    cached: true,
  })), ["4K", "DV", "Remux", "TrueHD 7.1", "Optical native", "Cached"]);
  assert.deepEqual(plain(api.printBadges({ parsed: { resolution: 720, hdr: "SDR", audio: "UNKNOWN" } })), ["720p"]);
  assert.deepEqual(plain(api.printBadges(null)), []);

  const none = plain(api.readinessSteps({ slots: [] }, [], 0));
  assert.deepEqual(none.map((s) => s.done), [false, false, false]);
  const status = { slots: [{ role: "catalog", slot: "tmdb", configured: true }] };
  assert.deepEqual(plain(api.readinessSteps(status, [{ online: false }], 1)).map((s) => s.done), [true, true, false]);
  assert.deepEqual(plain(api.readinessSteps(status, [{ online: true }], 0)).map((s) => s.done), [true, false, true]);
  const playback = { ...status, playback_addon_configured: true, scraper_plugin_installed: false, debrid_plugin_installed: false };
  assert.equal(api.readinessSteps(playback, [], 0)[1].done, true, "locked list still shows playback");
  assert.equal(api.needsProviderPack(playback), false);
  assert.equal(api.readinessSteps({ ...status, playback_addon_configured: false }, [], 1)[1].done, false,
    "a subtitle or info-hash addon cannot supply playback by itself");
});

test("shared prose without a link waits for an explicit Search", async () => {
  const calls = [];
  const fetchImpl = async (url) => {
    calls.push(url);
    return { ok: true, status: 200, headers: { get: () => "application/json" }, json: async () => [] };
  };
  const remote = loadRemoteHelpers({ fetchImpl, href: "http://127.0.0.1:7420/remote?text=my%20private%20note" });
  await remote.api.applyLocationIntent();
  assert.equal(remote.api.searchValue, "my private note");
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.deepEqual(calls.filter((u) => String(u).includes("/api/v1/search") || String(u).includes("/throw/")), []);
  assert.equal(remote.elementById("search-status").textContent, "Tap Search to look this up.");
});

test("Choose print for a spine film resolves the film itself, never the parent series", () => {
  const { api } = loadRemoteHelpers();
  const [, film] = plain(api.seasonPillsFromWork({ spine: [
    { work_id: 7, media_id: "al:154587", label: "Season 1", title: "Frieren", year: 2023, entity_kind: "cour" },
    { work_id: 9, media_id: "al:999001", label: "Movie", title: "Frieren: The Movie", year: 2025, entity_kind: "movie" },
  ] }));
  const target = plain(api.episodeFromUnit({ unit: 1 }, film)).target;
  assert.equal(target.workId, 9);
  const parent = { title: "Frieren: Beyond Journey's End", year: 2023, kind: "anime" };
  const parentItem = { ids: { tmdb: 209867, imdb: "tt22248376", trakt: null } };
  const body = plain(api.streamResolveBody(parent, target, parentItem, "tv-1"));
  assert.equal(body.media_id, "al:999001");
  assert.equal(body.work_id, 9);
  assert.equal(body.kind, "movie");
  assert.equal(body.title, "Frieren: The Movie");
  assert.equal(body.year, 2025);
  assert.deepEqual(body.ids, { tmdb: null, imdb: null, trakt: null });
  assert.equal(body.season, null);
  assert.equal(body.episode, null);
  assert.ok(!("unit" in body));
  // Without its own year the film sends none rather than the parent's.
  const noYear = plain(api.streamResolveBody(parent, { ...target, year: null }, parentItem, null));
  assert.equal(noYear.year, null);
});

/* ---------- Wave 3B: Watch here, the playhead lease and tonight's audience ---------- */

const settle = async (rounds = 12) => {
  for (let i = 0; i < rounds; i++) await new Promise((resolve) => setImmediate(resolve));
};

function jsonReply(status, body, extraHeaders = {}) {
  const lower = Object.fromEntries(Object.entries(extraHeaders || {}).map(([k, v]) => [k.toLowerCase(), String(v)]));
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: {
      get: (name) => {
        const key = String(name || "").toLowerCase();
        if (Object.hasOwn(lower, key)) return lower[key];
        return key === "content-type" ? "application/json" : null;
      },
    },
    json: async () => body,
  };
}

const TV = { device_id: "tv-1", name: "Living Room", model: "Shield", online: true };
const IPHONE = { userAgent: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1", maxTouchPoints: 5 };
const IPAD = { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15", maxTouchPoints: 5 };
const MAC = { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15", maxTouchPoints: 0 };
const PIXEL = { userAgent: "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36", maxTouchPoints: 5 };
const WINDOWS = { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36", maxTouchPoints: 0 };
const PLAYING = {
  media_id: "series:1399",
  title: "Winter Is Coming",
  subtitle: "S1 · E1",
  position_secs: 4360,
  duration_secs: 7440,
  paused: false,
  stream_badge: "1080p",
  playback_id: "tv-play-1",
  season: 1,
  episode: 1,
};
const SESSION = {
  sid: "s1",
  playback_id: "phone-1",
  lane: "direct",
  url: "/api/v1/watch/s1/file?c=cap&v=0",
  start_secs: 4355,
  duration_secs: 7440,
  title: "Winter Is Coming",
  subtitle: "S1 · E1",
  truth: "Same print",
  from_device: "tv-1",
  from_name: "Living Room",
  audience: { kind: "everyone" },
  media_id: "series:1399",
  season: 1,
  episode: 1,
  idle_secs: 60,
};

function textReply(status, text) {
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: { get: () => "application/vnd.apple.mpegurl" },
    text: async () => text,
    arrayBuffer: async () => new TextEncoder().encode(text).buffer,
  };
}

/**
 * A remote whose brain answers from `routes` ("METHOD /path" → (body) => [status, reply]); a
 * string reply is served as text or bytes (playlists and segments).
 */
function watchRemote(routes = {}, options = {}) {
  const calls = [];
  const fetchImpl = async (url, init = {}) => {
    const path = String(url).replace(/^https?:\/\/[^/]+/, "");
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ path, method, body, headers: init.headers || {} });
    const handler = routes[`${method} ${path.split("?")[0]}`];
    if (!handler) return jsonReply(404, { error: "not found" });
    const [status, reply, replyHeaders] = await handler(body, calls, init);
    return typeof reply === "string" ? textReply(status, reply) : jsonReply(status, reply, replyHeaders);
  };
  const remote = loadRemoteHelpers({
    fetchImpl,
    ...options,
    globals: {
      ...options.globals,
    },
  });
  const video = remote.elementById("watch-video");
  Object.assign(video, { paused: true, currentTime: 0, duration: Number.NaN, readyState: 2, plays: 0, pauses: 0 });
  Object.defineProperty(video, "buffered", {
    configurable: true,
    get: () => video.src?.startsWith("blob:") ? { length: 0 } : { length: 1, start: () => 0, end: () => SESSION.duration_secs },
  });
  video.play = async () => { video.plays += 1; video.paused = false; };
  video.pause = () => { video.pauses += 1; video.paused = true; };
  const sent = (suffix) => calls.filter((c) => c.path.split("?")[0].endsWith(suffix));
  return { remote, calls, video, sent, storage: remote.storage };
}

function catchRoutes(overrides = {}) {
  return {
    "POST /api/v1/plans": (body) => [200, body.intent === "catch"
      ? { plan_id: "p-catch", intent: "catch", risk: "medium", effects: [], preconditions: { room_rev: 3, online: true }, preview: { lane: "direct", truth: "Same print", start_secs: 4355, audience: { kind: "everyone" } } }
      : { plan_id: "p-throw", intent: "throw", risk: "medium", effects: [], preconditions: { room_rev: 3, online: true }, preview: { audience: { kind: "everyone" } } }],
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: SESSION }],
    "POST /api/v1/plans/p-throw/commit": () => [200, { plan_id: "p-throw", command_id: "c2", state: "confirmed" }],
    "GET /api/v1/watch/s1": () => [200, { ...SESSION, subtitles: [{ id: 1, label: "English", lang: "en", vtt_url: "/api/v1/watch/s1/subs/1.vtt?c=cap", playlist_url: "/api/v1/watch/s1/subs/1.m3u8?c=cap" }] }],
    "POST /api/v1/watch/s1/claim": (body) => [200, { playback_id: "phone-1", epoch: 2, owner_name: "iPhone", position_secs: body.position_secs }],
    "POST /api/v1/watch/s1/release": () => [200, { ok: true, lease: null }],
    "POST /api/v1/progress": () => [200, { ok: true, applied: true }],
    ...overrides,
  };
}

/** TV playing → tap Watch here → first frame on the phone. */
async function caught(routes, options) {
  const harness = watchRemote(routes || catchRoutes(), options);
  const { remote, video } = harness;
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  await settle();
  return harness;
}

test("Watch Here measures active time for Radar across Catch, pause, seek and resume", async () => {
  let now = 0;
  const { video, sent, remote } = await caught(catchRoutes(), { globals: { performance: { now: () => now } } });
  const play = seconds => {
    video.paused = false;
    video.dispatch("playing");
    for (let i = 0; i < seconds; i++) {
      now += 1000;
      video.currentTime += 1;
      video.dispatch("timeupdate");
    }
    video.paused = true;
    video.dispatch("pause");
  };
  play(27);
  await settle();
  const report = () => sent("/api/v1/progress").at(-1).body;
  assert.equal(report().watched_secs, 27);
  assert.ok(report().position_secs > 4000);
  now += 20_000;
  video.currentTime += 30;
  video.dispatch("seeking");
  video.dispatch("seeked");
  video.dispatch("timeupdate");
  play(2);
  video.paused = false;
  video.dispatch("playing");
  video.currentTime += 0.875;
  now += 875;
  video.dispatch("timeupdate");
  video.currentTime += 0.1875;
  now += 187.5;
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(report().watched_secs, 30.0625);
});

test("Watch here: the row tells the truth, buffers at pos−5s and pauses the TV only after the phone's first frame", async () => {
  const { remote, calls, video, sent } = watchRemote(catchRoutes());
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();

  const row = remote.elementById("catch-here");
  assert.equal(row.hidden, false);
  assert.equal(remote.elementById("catch-title").textContent, "Watch here · 1:12:35");
  assert.equal(remote.elementById("catch-truth").textContent, "Same print");
  const preview = sent("/api/v1/plans")[0];
  assert.equal(preview.body.intent, "catch");
  assert.equal(preview.body.from, "tv-1");
  assert.equal(preview.body.screen.device_class, "browser");
  assert.equal(preview.body.idempotency_key, undefined, "the lazy preview never commits");

  row.dispatch("click");
  await settle();
  // Reuses the fresh preview plan from maybePlanCatch without a second POST /api/v1/plans RTT.
  assert.equal(sent("/api/v1/plans").length, 1);
  const [commit] = sent("/commit");
  assert.ok(commit);
  assert.equal(remote.elementById("watch").hidden, false, "the now card becomes the player");
  assert.equal(remote.elementById("now-live").hidden, true);
  assert.equal(video.src, "http://127.0.0.1:7420/api/v1/watch/s1/file?c=cap&v=0");
  assert.equal(remote.elementById("watch-truth").textContent, "Same print");
  assert.equal(remote.elementById("watch-send-label").textContent, "Send to Living Room");
  assert.equal(sent("/claim").length, 0, "the TV keeps playing until the phone shows a frame");

  video.dispatch("loadedmetadata");
  assert.equal(video.currentTime, 4355, "buffered from five seconds before the TV's position");
  video.dispatch("playing");
  await settle();
  const [claim] = sent("/claim");
  assert.equal(claim.body.position_secs, 4355);
  assert.equal(remote.elementById("toast-text").textContent, "Moved to this phone");
  assert.equal(remote.elementById("toast-action").textContent, "Undo");
  assert.equal(remote.elementById("toast-action").hidden, false);
  assert.ok(calls.some((c) => c.method === "GET" && c.path === "/api/v1/watch/s1"), "subtitles are fetched after the catch");
  assert.equal(remote.elementById("watch-subs-value").textContent, "Off");

  remote.elementById("toast-action").dispatch("click");
  await settle();
  const [release] = sent("/release");
  assert.deepEqual(release.body, { undo: true, position_secs: 4355 });
  assert.equal(remote.elementById("watch").hidden, true);
  assert.equal(remote.elementById("toast-text").textContent, "Back on Living Room");
  assert.equal(remote.api.watchState.session, null);
});

test("Watch here hides when nothing on this phone can play it, and a failed catch leaves the TV alone", async () => {
  const unavailable = catchRoutes({
    "POST /api/v1/plans": () => [200, { plan_id: "p-x", intent: "catch", preconditions: { room_rev: 1, online: true }, preview: { lane: "unavailable", truth: "This one only plays on the TV", audience: { kind: "everyone" } } }],
  });
  const { remote, sent } = watchRemote(unavailable);
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  assert.equal(remote.elementById("catch-here").hidden, true);
  assert.equal(sent("/commit").length, 0);

  const api = remote.api;
  assert.equal(api.catchRowFor({ online: true, nowPlaying: PLAYING }, null).truth, "Checking what plays here…");
  assert.equal(api.catchRowFor({ online: true, nowPlaying: PLAYING }, { failed: true }), null);
  assert.equal(api.catchRowFor({ online: false, nowPlaying: PLAYING }, null), null);
  assert.equal(api.catchRowFor({ online: true, nowPlaying: { ...PLAYING, position_secs: 3 } }, null).startSecs, 0);

  const stale = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [409, { error: "stale", code: "STALE", state: "stale", diff: ["Living Room changed what it is showing"] }],
  });
  const second = watchRemote(stale);
  await second.remote.api.connect();
  second.remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  second.remote.elementById("catch-here").dispatch("click");
  await settle();
  assert.equal(second.remote.elementById("watch").hidden, true);
  assert.equal(second.remote.elementById("toast-text").textContent, "Living Room changed what it’s showing — try again");
  assert.equal(second.sent("/claim").length, 0);
});

test("the phone's progress is fenced: superseded or moved elsewhere pauses here, calmly", async () => {
  let reply = { ok: true, applied: true };
  const { remote, video, sent } = await caught(catchRoutes({ "POST /api/v1/progress": () => [200, reply] }));

  video.currentTime = 4400;
  video.paused = false;
  video.dispatch("pause");
  await settle();
  const [first] = sent("/api/v1/progress");
  assert.equal(first.body.playback_id, "phone-1");
  assert.equal(first.body.event_seq, 1);
  assert.equal(first.body.viewer_id, "household");
  assert.equal(first.body.kind, "series");
  assert.equal(first.body.season, 1);
  assert.equal(first.body.position_secs, 4400);
  assert.equal(first.body.watched, false);

  // Our own lease broadcast is not a move.
  remote.socket.receive({ type: "playhead_moved", media_id: "series:1399", season: 1, episode: 1, position_secs: 4400, owner_name: "iPhone", playback_id: "phone-1", epoch: 2 });
  assert.equal(remote.elementById("watch-hold").textContent, "");
  // Another episode moving is not ours either.
  remote.socket.receive({ type: "playhead_moved", media_id: "series:1399", season: 1, episode: 2, position_secs: 10, owner_name: "Living Room", playback_id: "tv-play-9", epoch: 1 });
  assert.equal(remote.elementById("watch-hold").textContent, "");

  reply = { ok: true, applied: false, reason: "superseded", owner_name: "Living Room" };
  video.paused = false;
  video.dispatch("pause");
  await settle();
  assert.equal(sent("/api/v1/progress")[1].body.event_seq, 2);
  assert.equal(remote.elementById("watch-hold").textContent, "Playing on Living Room now");
  assert.equal(remote.api.watchState.claimed, false);

  // Claim again, then the TV takes it back over the socket.
  video.paused = false;
  video.dispatch("playing");
  await settle();
  assert.equal(remote.api.watchState.claimed, true);
  const pausesBefore = video.pauses;
  video.paused = false;
  remote.socket.receive({ type: "playhead_moved", media_id: "series:1399", season: 1, episode: 1, position_secs: 4410, owner_name: "Living Room", playback_id: "tv-play-2", epoch: 4, owner_device: "tv-1" });
  assert.equal(video.pauses, pausesBefore + 1);
  assert.equal(remote.elementById("watch-hold").textContent, "Playing on Living Room now");

  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(remote.elementById("watch").hidden, true);
  assert.equal(sent("/release").at(-1).body.undo, undefined);
});

test("Sleep pauses, never marks watched, tags the timer bookmark and offers Doze Rewind", async () => {
  const { remote, video, sent } = await caught();
  const api = remote.api;
  assert.deepEqual(["off", 15, 30, 45, "episode"].map(api.sleepNext), [15, 30, 45, "episode", "off"]);
  assert.equal(api.sleepChipValue({ step: "off" }, 0), "Off");
  assert.equal(api.sleepChipValue({ step: 15, until: 15 * 60000 }, 60000), "14 min");
  assert.equal(api.sleepChipValue({ step: "episode" }, 0), "End of episode");
  assert.equal(api.sleepDue({ step: 15, until: 1000 }, 999), false);
  assert.equal(api.sleepDue({ step: 15, until: 1000 }, 1000), true);
  assert.equal(api.sleepDue({ step: "episode" }, 10 ** 12), false);
  assert.equal(api.sleepDue({ step: "episode" }, 0, true), true);

  const chip = remote.elementById("watch-sleep");
  const value = remote.elementById("watch-sleep-value");
  video.currentTime = 4380;
  chip.dispatch("click");
  assert.equal(value.textContent, "15 min");
  chip.dispatch("click");
  chip.dispatch("click");
  chip.dispatch("click");
  assert.equal(value.textContent, "End of episode");
  chip.dispatch("click");
  assert.equal(value.textContent, "Off");
  chip.dispatch("click");
  assert.equal(value.textContent, "15 min");
  assert.equal(api.watchState.sleep.bookmark, 4380);

  video.currentTime = 7000; // dozed off; the episode played on
  video.paused = false;
  await api.fireSleep();
  await settle();
  assert.equal(video.paused, true);
  const report = sent("/api/v1/progress").at(-1).body;
  assert.equal(report.timer_bookmark_secs, 4380);
  assert.equal(report.position_secs, 7000);
  assert.equal(report.watched, false, "94% through, but a sleep timer never marks watched");
  assert.equal(value.textContent, "Off");
  assert.equal(remote.elementById("watch-resume").hidden, false);
  assert.equal(remote.elementById("watch-resume-label").textContent, "Resume at 1:13:00");

  const plays = video.plays;
  remote.elementById("watch-resume").dispatch("click");
  assert.equal(video.currentTime, 4380);
  assert.equal(video.plays, plays + 1);
  assert.equal(remote.elementById("watch-resume").hidden, true);

  const plain = api.progressBody(SESSION, { position: 7000, duration: 7440, seq: 9, audience: { kind: "everyone" } });
  assert.equal(plain.watched, true);
  assert.equal("timer_bookmark_secs" in plain, false);
  video.paused = false;
  video.dispatch("playing");
  video.currentTime = 7000;
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(sent("/api/v1/progress").at(-1).body.watched, true);
});

test("closing after sleep sends no second progress report", async () => {
  const { remote, video, sent } = await caught();
  const api = remote.api;
  video.currentTime = 4380;
  api.setSleep(15);
  video.currentTime = 7000;
  video.paused = false;
  await api.fireSleep();
  await settle();
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  const updates = sent("/api/v1/progress").map(r => r.body);
  assert.equal(updates.length, 1);
  assert.equal(updates[0].watched, false);
  assert.equal(updates[0].timer_bookmark_secs, 4380);
});

test("Rotate turns the stage 90° for watching on your side", async () => {
  const { remote } = await caught();
  const api = remote.api;
  assert.deepEqual([0, 90, 270].map(api.rotateNext), [90, 270, 0]);
  const watchNode = remote.elementById("watch");
  const chip = remote.elementById("watch-rotate");
  const upright = remote.elementById("watch-upright");
  assert.equal(watchNode.dataset.rotate, "0");
  assert.equal(upright.hidden, true);
  chip.dispatch("click");
  assert.equal(watchNode.dataset.rotate, "90");
  assert.equal(remote.elementById("watch-rotate-value").textContent, "Right");
  assert.equal(upright.hidden, false);
  chip.dispatch("click");
  assert.equal(watchNode.dataset.rotate, "270");
  assert.equal(remote.elementById("watch-rotate-value").textContent, "Left");
  upright.dispatch("click");
  assert.equal(watchNode.dataset.rotate, "0");
  assert.equal(remote.elementById("watch-rotate-value").textContent, "Off");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Send to Living Room plans a throw from pos−5s and hands over only once the TV confirms", async () => {
  const { remote, video, sent } = await caught();
  assert.equal(remote.api.sendBackStart(3), 0);
  video.currentTime = 5000;
  remote.elementById("watch-send").dispatch("click");
  await settle();
  const throwPlan = sent("/api/v1/plans").find((c) => c.body.intent === "throw");
  assert.equal(throwPlan.body.to, "tv-1");
  assert.equal(throwPlan.body.session, "s1");
  assert.equal(throwPlan.body.start_secs, 4995);
  const commit = sent("/api/v1/plans/p-throw/commit")[0];
  assert.equal(commit.body.idempotency_key, throwPlan.body.idempotency_key);
  assert.equal(video.paused, true);
  const release = sent("/release").at(-1);
  assert.equal(release.body.undo, undefined);
  assert.equal(release.body.position_secs, 5000);
  assert.equal(remote.elementById("watch").hidden, true);
  assert.equal(remote.elementById("toast-text").textContent, "Back on Living Room");

  // Unconfirmed: the phone keeps playing.
  const unconfirmed = await caught(catchRoutes({
    "POST /api/v1/plans/p-throw/commit": () => [200, { plan_id: "p-throw", command_id: "c3", state: "sent_unconfirmed" }],
  }));
  unconfirmed.video.paused = false;
  unconfirmed.remote.elementById("watch-send").dispatch("click");
  await settle();
  assert.equal(unconfirmed.video.paused, false);
  assert.equal(unconfirmed.remote.elementById("watch").hidden, false);
  assert.equal(unconfirmed.remote.elementById("toast-text").textContent, "Living Room hasn’t started yet — still playing here");

  // The TV falls asleep: the button says so and does nothing.
  unconfirmed.remote.socket.receive({ type: "device_list", devices: [{ ...TV, online: false, now_playing: null }] });
  const send = unconfirmed.remote.elementById("watch-send");
  assert.equal(send.disabled, true);
  assert.equal(unconfirmed.remote.elementById("watch-send-label").textContent, "Living Room is off");
  unconfirmed.remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Open in Infuse / VLC / IINA asks once, then opens the revocable ticket directly", async () => {
  const routes = catchRoutes({
    "POST /api/v1/watch/s1/handoff": () => [200, {
      url: "/api/v1/watch/s1/file?c=ticket",
      expires_in: 14400,
      players: ["infuse://x-callback-url/play?url={url}", "vlc-x-callback://x-callback-url/stream?url={url}", "iina://weblink?url={url}"],
    }],
  });
  const { remote, storage, sent } = await caught(routes, { navigator: MAC });
  const api = remote.api;
  assert.equal(api.playerIdFor("vlc-x-callback://x-callback-url/stream?url={url}"), "vlc");
  assert.equal(api.playerHref("iina://weblink?url={url}", "http://brain/a b"), "iina://weblink?url=http%3A%2F%2Fbrain%2Fa%20b");
  assert.equal(remote.elementById("watch-open-label").textContent, "Open in Infuse / VLC / IINA");
  remote.elementById("watch-open").dispatch("click");
  await settle();
  assert.equal(sent("/handoff").length, 0, "the first tap asks which app");

  storage.set("velvet.player", "infuse");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  const again = await caught(routes, { navigator: MAC });
  again.storage.set("velvet.player", "infuse");
  again.remote.elementById("watch-open").dispatch("click");
  await settle();
  assert.equal(again.sent("/handoff").length, 1);
  assert.equal(again.remote.api.watchState.claimed, true, "the TV pauses when the other app opens");
  again.remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Tonight's audience: the room bar, Guest night, named viewers and the brain's 4 AM decay", async () => {
  const routes = {
    "POST /api/v1/devices/tv-1/audience": (body) => [200, { ok: true, audience: body.audience }],
  };
  const { remote, storage, sent } = watchRemote(routes);
  const api = remote.api;
  assert.equal(api.audienceLabel({ kind: "guest" }), "Guest night");
  assert.equal(api.audienceLabel({ kind: "viewer", name: "  Sam " }), "Sam");
  assert.equal(api.audienceLabel({ kind: "viewer", name: "" }), "Everyone");
  assert.equal(api.audienceLabel(null), "Everyone");
  assert.equal(api.viewerIdFor({ kind: "viewer", name: "Sam" }), "viewer:sam");
  assert.equal(api.viewerIdFor({ kind: "guest" }), "guest");
  assert.equal(api.viewerIdFor({ kind: "everyone" }), "household");
  assert.equal(api.audienceDetail({ kind: "guest" }), "Nothing tonight is saved to history. Ends when the TV sleeps.");
  assert.deepEqual(plain(api.audienceOptions(["Sam"], { kind: "viewer", name: "Robin" })).map(api.audienceLabel), ["Everyone", "Robin", "Sam", "Guest night"]);

  await remote.api.connect();
  const bar = remote.elementById("room-bar");
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null, audience: { kind: "guest" } }] });
  assert.equal(bar.hidden, false);
  assert.equal(remote.elementById("room-bar-room").textContent, "Living Room");
  assert.equal(remote.elementById("room-bar-audience").textContent, "Guest night");
  assert.equal(bar.getAttribute("aria-label"), "Tonight’s audience on Living Room: Guest night");
  // The brain decays a TV's audience at 4 AM or when it sleeps; the bar follows.
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  assert.equal(remote.elementById("room-bar-audience").textContent, "Everyone");

  remote.elementById("audience-name").value = "  Sam ";
  remote.elementById("audience-add").dispatch("submit", { preventDefault() {} });
  await settle();
  const [chosen] = sent("/api/v1/devices/tv-1/audience");
  assert.deepEqual(chosen.body, { audience: { kind: "viewer", name: "Sam" } });
  assert.deepEqual(JSON.parse(storage.get("velvet.viewers")), ["Sam"]);
  assert.equal(remote.elementById("room-bar-audience").textContent, "Sam");

  // A guest catch inherits the audience: the phone keeps it and writes nothing.
  const guestSession = { ...SESSION, audience: { kind: "guest" } };
  const guest = await caught(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: guestSession }],
    "POST /api/v1/progress": () => [200, { ok: true, applied: false, reason: "guest" }],
  }));
  assert.equal(guest.storage.get("velvet.audience"), JSON.stringify({ kind: "guest" }));
  assert.equal(guest.remote.elementById("watch-truth").textContent, "Same print · Guest night");
  guest.video.paused = false;
  guest.video.dispatch("pause");
  await settle();
  assert.equal(guest.sent("/api/v1/progress").at(-1).body.viewer_id, "guest");
  assert.equal(guest.remote.elementById("watch-hold").textContent, "", "a guest reply is not a move");
  guest.remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("the MSE feeder's playlist parser and lane choice match the brain's HLS output", () => {
  const { api } = loadRemoteHelpers();
  const base = "http://127.0.0.1:7420/api/v1/watch/s1/index.m3u8?c=cap&v=0";
  const vod = api.parseMediaPlaylist([
    "#EXTM3U", "#EXT-X-VERSION:7", "#EXT-X-TARGETDURATION:3", "#EXT-X-PLAYLIST-TYPE:VOD", "#EXT-X-MEDIA-SEQUENCE:0",
    '#EXT-X-MAP:URI="init.mp4?c=cap&v=0"',
    "#EXTINF:2.000,", "seg/0.m4s?c=cap&v=0",
    "#EXTINF:2.000,", "seg/1.m4s?c=cap&v=0",
    "#EXTINF:1.500,", "seg/2.m4s?c=cap&v=0",
    "#EXT-X-ENDLIST",
  ].join("\n"), base);
  assert.equal(vod.init, "http://127.0.0.1:7420/api/v1/watch/s1/init.mp4?c=cap&v=0");
  assert.equal(vod.ended, true);
  assert.equal(vod.total, 5.5);
  assert.deepEqual(plain(vod.segments.map((s) => [s.start, s.sn])), [[0, 0], [2, 1], [4, 2]]);
  assert.equal(vod.segments[1].url, "http://127.0.0.1:7420/api/v1/watch/s1/seg/1.m4s?c=cap&v=0");
  assert.equal(api.segmentIndexAt(vod.segments, 0), 0);
  assert.equal(api.segmentIndexAt(vod.segments, 3.9), 1);
  assert.equal(api.segmentIndexAt(vod.segments, 4), 2);
  assert.equal(api.segmentIndexAt(vod.segments, 99), 2);
  const event = api.parseMediaPlaylist("#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI=\"ev/1/init.mp4\"\n#EXTINF:2.0,\nev/1/0.m4s\n", base);
  assert.equal(event.ended, false);
  assert.equal(event.segments.length, 1);

  const remux = { ...SESSION, lane: "remux", url: "/api/v1/watch/s1/index.m3u8?c=cap&v=0", mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"' };
  assert.equal(api.watchLaneFor(remux, { native_hls: true }).kind, "native");
  assert.equal(api.watchLaneFor(remux, { mse: true }, () => true).kind, "mse");
  assert.equal(api.watchLaneFor(remux, { mse: true }, () => false).kind, "handoff");
  assert.equal(api.watchLaneFor(SESSION, {}).kind, "direct");
  assert.equal(api.watchLaneFor({ ...SESSION, lane: "handoff", url: undefined }, { native_hls: true }).kind, "handoff");
  assert.equal(api.kindFor("movie:603"), "movie");
  assert.equal(api.kindFor("kitsu:1"), "anime");
  assert.equal(api.kindFor("tt0944947", 1), "series");
  const caps = api.screenCaps();
  assert.equal(caps.device_class, "browser");
  assert.equal(caps.native_hls, false, "no guessing when the browser can't say");
});

test("Chromium prefers MSE despite a native HLS maybe, while Apple Safari keeps native HLS", () => {
  const video = { canPlayType: (type) => type === "application/vnd.apple.mpegurl" ? "maybe" : "" };
  const remux = { ...SESSION, lane: "remux", mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"' };
  class MediaSource {
    static isTypeSupported(type) {
      return [remux.mime, 'video/mp4; codecs="hvc1.1.6.L120.90"', 'video/mp4; codecs="av01.0.08M.10"'].includes(type);
    }
  }
  for (const navigator of [PIXEL, WINDOWS, IPHONE, IPAD, MAC]) {
    const { api } = loadRemoteHelpers({ navigator, globals: { MediaSource } });
    const caps = api.screenCaps(video);
    const apple = [IPHONE, IPAD, MAC].includes(navigator);
    assert.equal(caps.native_hls, true);
    assert.equal(caps.mse, true);
    assert.equal(caps.apple, apple);
    assert.equal(caps.prefer_native_hls, apple);
    assert.equal(api.watchLaneFor(remux, caps).kind, apple ? "native" : "mse");
    assert.equal(caps.hevc, true);
    assert.equal(caps.hevc_10, false);
    assert.equal(caps.av1, false);
    assert.equal(caps.av1_10, true);
    assert.equal(api.watchLaneFor(remux, caps, () => false).kind, "native");
  }
});

test("iOS 17.1+ Safari with ManagedMediaSource unlocks MSE /stream.mp4 while legacy iOS stays native HLS", () => {
  const video = { canPlayType: (type) => type === "application/vnd.apple.mpegurl" ? "maybe" : "" };
  const remux = {
    ...SESSION,
    lane: "remux",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    stream_url: "/api/v1/watch/s1/stream.mp4?c=cap&v=1",
  };
  class ManagedMediaSource {
    static isTypeSupported(type) {
      return [remux.mime, 'video/mp4; codecs="hvc1.1.6.L120.90"', 'audio/mp4; codecs="ec-3"'].includes(type);
    }
  }
  const modern = loadRemoteHelpers({ navigator: IPHONE, globals: { ManagedMediaSource } });
  const mCaps = modern.api.screenCaps(video);
  assert.equal(mCaps.native_hls, true);
  assert.equal(mCaps.mse, true);
  assert.equal(mCaps.prefer_native_hls, false);
  assert.equal(mCaps.audio_decode.includes("eac3"), true);
  const mLane = modern.api.watchLaneFor(remux, mCaps);
  assert.equal(mLane.kind, "mse");
  assert.equal(mLane.streamUrl, remux.stream_url);

  const legacy = loadRemoteHelpers({ navigator: IPHONE, globals: {} });
  const lCaps = legacy.api.screenCaps(video);
  assert.equal(lCaps.native_hls, true);
  assert.equal(lCaps.mse, false);
  assert.equal(lCaps.prefer_native_hls, true);
  assert.equal(legacy.api.watchLaneFor(remux, lCaps).kind, "native");
});

test("Wave 3B contract fixtures: a thrown start, the playhead moving and tonight's audience", async () => {
  const events = JSON.parse(fs.readFileSync(path.join(ROOT, "testdata/contract/remote_events.json"), "utf8"));
  const thrown = events.findLast((e) => e.type === "play_media");
  const moved = events.findLast((e) => e.type === "playhead_moved");
  const room = events.findLast((e) => e.type === "device_list");
  assert.equal(thrown.start_secs, 4313.5);
  assert.equal(moved.playback_id, "phone-1");

  const remote = loadRemoteHelpers();
  await remote.api.connect();
  remote.socket.receive(room);
  assert.equal(remote.elementById("room-bar-audience").textContent, "Guest night");
  assert.equal(remote.elementById("catch-title").textContent, "Watch here · 1:11:53");
  remote.socket.receive(moved); // nothing is playing here: ignored
  assert.equal(remote.api.watchState.session, null);
  await settle();
});

/* ---------- Wave 3B sign-off: the bedside player, the audience sheet and the polish ---------- */

/** A MediaSource stand-in with controllable append timing and per-segment timestamps. */
function fakeMse({ rangeFor, finishAppend = (_, finish) => setTimeout(finish, 0) } = {}) {
  const sources = [];
  class FakeSourceBuffer {
    mode = "segments";
    updating = false;
    appends = 0;
    ranges = [];
    listeners = new Map();
    get buffered() {
      const merged = [];
      for (const [start, end] of [...this.ranges].sort((a, b) => a[0] - b[0])) {
        const last = merged.at(-1);
        if (last && start <= last[1]) last[1] = Math.max(end, last[1]);
        else merged.push([start, end]);
      }
      return { length: merged.length, start: (i) => merged[i][0], end: (i) => merged[i][1] };
    }
    addEventListener(type, handler) { this.listeners.set(type, handler); }
    removeEventListener(type) { this.listeners.delete(type); }
    appendBuffer(bytes) {
      assert.equal(this.updating, false, "SourceBuffer updates are serialized");
      this.updating = true;
      const payload = new TextDecoder().decode(bytes);
      const index = this.appends++ - 1;
      finishAppend(payload, () => {
        const range = rangeFor ? rangeFor(payload) : index >= 0 ? [index * 2, index * 2 + 2] : null;
        if (range) this.ranges.push(range);
        this.updating = false;
        this.listeners.get("updateend")?.();
      });
    }
    remove(_, end) {
      assert.equal(this.updating, false, "removal waits for append");
      this.ranges = this.ranges.filter((range) => range[1] > end).map(([start, until]) => [Math.max(start, end), until]);
      queueMicrotask(() => this.listeners.get("updateend")?.());
    }
  }
  class MediaSource {
    static isTypeSupported() { return true; }
    readyState = "open";
    listeners = new Map();
    constructor() { sources.push(this); }
    addEventListener(type, handler) { this.listeners.set(type, handler); }
    open() { this.listeners.get("sourceopen")?.(); }
    addSourceBuffer() { return this.buffer = new FakeSourceBuffer(); }
    endOfStream() {}
  }
  class TestURL extends URL {
    static createObjectURL() { return "blob:velvet"; }
    static revokeObjectURL() {}
  }
  return { MediaSource, URL: TestURL, sources };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function watchClock() {
  let now = 0;
  let sequence = 0;
  const timers = new Map();
  return {
    globals: {
      performance: { now: () => now },
      setTimeout(run, delay) {
        const id = ++sequence;
        timers.set(id, { time: now + delay, run });
        return id;
      },
      clearTimeout(id) { timers.delete(id); },
    },
    async advance(ms) {
      const end = now + ms;
      for (;;) {
        const next = [...timers].filter(([, timer]) => timer.time <= end).sort((a, b) => a[1].time - b[1].time)[0];
        if (!next) break;
        const [id, timer] = next;
        timers.delete(id);
        now = timer.time;
        timer.run();
        await settle(1);
      }
      now = end;
    },
  };
}

async function catchRemux(t, { playlist = "vod", start = 0, count = 60, rangeFor, finishAppend, beforeCatch, overrides = {} } = {}) {
  const mse = fakeMse({ rangeFor, finishAppend: finishAppend ?? ((_, finish) => queueMicrotask(finish)) });
  const clock = watchClock();
  const session = {
    ...SESSION,
    lane: "remux",
    playlist,
    url: "/api/v1/watch/s1/index.m3u8",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    start_secs: start,
    offset_secs: playlist === "event" ? start : 0,
  };
  const base = "/api/v1/watch/s1";
  const segments = Array.from({ length: count }, (_, i) => i);
  const raw = [
    "#EXTM3U", '#EXT-X-MAP:URI="init.mp4"',
    ...segments.flatMap((i) => ["#EXTINF:2,", `seg/${i}.m4s`]),
    ...(playlist === "vod" ? ["#EXT-X-ENDLIST"] : []),
  ].join("\n");
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", state: "confirmed", watch: session }],
    [`GET ${base}`]: () => [200, session],
    [`GET ${base}/index.m3u8`]: () => [200, raw],
    [`GET ${base}/init.mp4`]: () => [200, "init"],
    ...Object.fromEntries(segments.map((i) => [`GET ${base}/seg/${i}.m4s`, () => [200, `seg${i}`]])),
    [`POST ${base}/resume`]: (body) => [200, { ...session, start_secs: body.position_secs, offset_secs: body.position_secs }],
    ...overrides,
  });
  const harness = watchRemote(routes, { navigator: PIXEL, globals: { ...clock.globals, MediaSource: mse.MediaSource, URL: mse.URL } });
  const { remote, video } = harness;
  beforeCatch?.(video);
  Object.defineProperty(video, "buffered", { get: () => mse.sources.at(-1)?.buffer?.buffered ?? { length: 0 } });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  t.after(async () => {
    remote.elementById("watch-stop").dispatch("click");
    await settle();
  });
  return { ...harness, mse, clock };
}

function fixtureRange(payload, gap = 0) {
  if (payload === "init") return null;
  const start = Number(payload.slice(3)) * 2;
  return [start + (start === 0 ? gap : 0), start + 2];
}

test("the Event feeder wakes from autoplay rejection through the play button or the media play event", async (t) => {
  for (const input of ["button", "event"]) {
    const { remote, video, sent, mse, clock } = await catchRemux(t, {
      playlist: "event", count: 1,
      beforeCatch(video) {
        video.play = () => Promise.reject(Object.assign(new Error("autoplay blocked"), { name: "NotAllowedError" }));
      },
    });
    mse.sources[0].open();
    await clock.advance(5000);
    assert.equal(remote.elementById("watch-hold").textContent, "Tap play to start");
    assert.equal(sent("/index.m3u8").length, 1, "the rejected player parks after filling");

    if (input === "button") {
      video.play = () => new Promise(() => {}); // No media play event until the browser has data.
      remote.elementById("watch-play").dispatch("click");
      assert.equal(video.paused, true);
    } else {
      video.paused = false;
      video.dispatch("play");
    }
    await clock.advance(0);
    assert.equal(sent("/index.m3u8").length, 2, `the ${input} wakes polling immediately`);
  }
});

test("a mid-file VOD catch fills only its forward buffer before metadata applies the seek", async (t) => {
  const { remote, video, calls, mse, clock } = await catchRemux(t, { start: 40, rangeFor: fixtureRange });
  video.readyState = 0;
  mse.sources[0].open();
  await clock.advance(5000);
  const segments = calls.filter((call) => call.path.endsWith(".m4s"));
  assert.equal(video.currentTime, 0, "the media element has not applied the seek");
  assert.equal(remote.api.watchState.pendingSeek, 40);
  assert.equal(segments[0].path, "/api/v1/watch/s1/seg/20.m4s");
  assert.equal(segments.length, 15, "30 seconds ahead of the requested title time");
  video.dispatch("loadedmetadata");
  assert.equal(video.currentTime, 40);
  assert.equal(remote.api.watchState.pendingSeek, null);
});

test("a seek during SourceBuffer append fetches the newly requested segment next", async (t) => {
  let finishOld;
  const { remote, video, calls, mse, clock } = await catchRemux(t, {
    count: 12, rangeFor: fixtureRange,
    finishAppend(payload, finish) {
      if (payload === "seg0") finishOld = finish;
      else queueMicrotask(finish);
    },
  });
  mse.sources[0].open();
  video.dispatch("loadedmetadata");
  await clock.advance(0);
  assert.equal(typeof finishOld, "function");
  assert.equal(mse.sources[0].buffer.updating, true);
  const scrub = remote.elementById("watch-scrub");
  scrub.value = "10";
  scrub.dispatch("change");
  assert.equal(remote.api.watchState.pendingSeek, 10);
  await clock.advance(500);
  assert.equal(calls.filter((call) => call.path.endsWith(".m4s")).length, 1);
  finishOld();
  await settle(1);
  await clock.advance(0);
  const segments = calls.filter((call) => call.path.endsWith(".m4s"));
  assert.equal(segments[1].path, "/api/v1/watch/s1/seg/5.m4s");
  assert.equal(video.currentTime, 10);
  assert.equal(remote.api.watchState.pendingSeek, null);
});

test("a measured startup gap snaps into the buffer and only the resolved frame claims the TV", async (t) => {
  const { remote, video, sent, mse, clock } = await catchRemux(t, { count: 2, rangeFor: (payload) => fixtureRange(payload, 0.65) });
  let frame;
  video.requestVideoFrameCallback = (callback) => { frame = callback; return 1; };
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  assert.equal(remote.api.watchState.pendingSeek, 0);
  assert.equal(frame, undefined, "waiting for a real buffered range");
  mse.sources[0].open();
  await clock.advance(0);
  assert.equal(video.currentTime, 0.66);
  assert.equal(remote.api.watchState.pendingSeek, null);
  video.dispatch("timeupdate");
  frame(0, { mediaTime: 0 });
  assert.equal(sent("/claim").length, 0, "a frame at the pre-snap time cannot claim the TV");
  frame(0, { mediaTime: 0.67 });
  await settle();
  assert.equal(sent("/claim")[0].body.position_secs, 0.66);
});

test("an Event seek beyond generated segments resumes at the requested title time", async (t) => {
  const { remote, video, sent, mse, clock } = await catchRemux(t, { playlist: "event", start: 100, count: 2 });
  mse.sources[0].open();
  video.dispatch("loadedmetadata");
  await clock.advance(0);
  assert.equal(remote.api.watchState.pendingSeek, null);
  remote.elementById("watch-forward").dispatch("click");
  await clock.advance(0);
  assert.deepEqual(sent("/resume").map((request) => request.body), [{ position_secs: 115 }]);
  assert.equal(remote.api.watchState.session.offset_secs, 115);
  assert.equal(remote.api.watchState.pendingSeek, 0);
});

test("a stalled catch retries once, keeps the TV playing and leaves Open in VLC enabled", async (t) => {
  const { remote, sent, mse, clock } = await catchRemux(t, { playlist: "event", start: 100, count: 1 });
  await clock.advance(27999);
  assert.equal(sent("/resume").length, 0);
  await clock.advance(1);
  assert.deepEqual(sent("/resume").map((request) => request.body), [{ position_secs: 100 }]);
  assert.equal(mse.sources.length, 2);
  await clock.advance(28000);
  assert.equal(sent("/resume").length, 1);
  assert.equal(sent("/claim").length, 0);
  assert.match(remote.elementById("watch-hold").textContent, /Playback stalled here/);
  assert.equal(remote.elementById("watch-open-label").textContent, "Open in VLC");
  assert.equal(remote.elementById("watch-open").disabled, false);
  let opened = false;
  remote.elementById("player-sheet").showModal = () => { opened = true; };
  remote.elementById("watch-open").dispatch("click");
  assert.equal(opened, true);
});

test("the bedside player: a tap on the picture plays or pauses, Escape turns it upright, and the disc leaves the tab order while playing", async () => {
  const { remote, video } = await caught();
  const { sandbox, documentDispatch } = remote;
  const stage = remote.elementById("watch-stage");
  const disc = remote.elementById("watch-disc");
  assert.equal(video.paused, false);
  assert.equal(remote.elementById("watch").dataset.state, "playing");
  assert.equal(disc.tabIndex, -1, "playing: the hidden disc can't take focus");
  assert.equal(disc.getAttribute("aria-hidden"), "true");

  stage.dispatch("click", { target: { closest: () => null } });
  assert.equal(video.paused, true, "a tap on the picture pauses");
  video.dispatch("pause");
  await settle();
  assert.equal(remote.elementById("watch").dataset.state, "paused");
  assert.equal(disc.tabIndex, 0);
  assert.equal(disc.getAttribute("aria-hidden"), "false");
  const plays = video.plays;
  stage.dispatch("click", { target: { closest: (sel) => (sel === "button" ? disc : null) } });
  assert.equal(video.plays, plays, "a tap on one of the stage's buttons is that button's");
  stage.dispatch("click", { target: { closest: () => null } });
  assert.equal(video.plays, plays + 1, "a tap on the picture plays");

  // Turned on your side: the page under the stage stops scrolling; Escape turns it back.
  const roots = new Set();
  const classList = { toggle: (name, on) => (on ? roots.add(name) : roots.delete(name)) };
  sandbox.document.documentElement = { classList };
  sandbox.document.body = { classList };
  remote.elementById("watch-rotate").dispatch("click");
  assert.equal(remote.elementById("watch").dataset.rotate, "90");
  assert.ok(roots.has("watch-rotated"));
  video.paused = false;
  stage.dispatch("click", { target: { closest: () => null } });
  assert.equal(video.paused, true, "the turned picture takes taps too");
  const sentBefore = remote.socket.sent.length;
  let prevented = false;
  documentDispatch("keydown", { key: "Escape", preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(remote.elementById("watch").dataset.rotate, "0");
  assert.equal(roots.has("watch-rotated"), false);
  assert.equal(remote.socket.sent.length, sentBefore, "Escape never sends Back to the TV while it turns the picture upright");

  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("watching here, the keyboard is the player's: nothing reaches the TV, Space and arrows act on this screen", async () => {
  const { remote, video } = await caught();
  const { sandbox, documentDispatch } = remote;
  sandbox.document.querySelector = () => null; // no sheet open
  const sentBefore = remote.socket.sent.length;
  const press = (key, extra = {}) => {
    let prevented = false;
    documentDispatch("keydown", { key, preventDefault() { prevented = true; }, ...extra });
    return prevented;
  };
  assert.equal(video.paused, false);
  assert.equal(press(" "), true);
  assert.equal(video.paused, true, "Space pauses here");
  const plays = video.plays;
  assert.equal(press("k"), true);
  await settle();
  assert.equal(video.plays, plays + 1, "K plays here");
  video.currentTime = 4400;
  press("ArrowLeft");
  assert.equal(video.currentTime, 4385, "← skips back 15 s here");
  press("ArrowRight");
  press("ArrowRight");
  assert.equal(video.currentTime, 4415, "→ skips ahead 15 s here");
  for (const key of ["ArrowUp", "ArrowDown", "Enter", "Backspace", "h", "t"]) {
    assert.equal(press(key), true, `${key} is swallowed`);
  }
  press("Enter", { shiftKey: true });
  press("f"); // no full screen on a phone: nothing happens
  const pausedBefore = video.paused;
  assert.equal(press("Escape"), false, "upright, Escape is the browser's");
  assert.equal(video.paused, pausedBefore);
  assert.equal(remote.socket.sent.length, sentBefore, "no key sent anything to the TV");

  // The disc hides while playing: if it had focus, focus moves to the play button.
  video.paused = true;
  video.dispatch("pause");
  await settle();
  const disc = remote.elementById("watch-disc");
  let focusedPlay = 0;
  remote.elementById("watch-play").focus = () => { focusedPlay += 1; };
  sandbox.document.activeElement = disc;
  video.paused = false;
  video.dispatch("playing");
  await settle();
  assert.equal(disc.getAttribute("aria-hidden"), "true");
  assert.equal(focusedPlay, 1, "focus never stays on the hidden disc");

  // Leaving the player leaves full screen with it.
  let exited = 0;
  sandbox.document.fullscreenElement = remote.elementById("watch-stage");
  sandbox.document.exitFullscreen = () => { exited += 1; return Promise.resolve(); };
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(exited, 1);
  assert.equal(remote.api.watchState.session, null);
});

test("a delayed first claim the brain refuses (the TV restarted) pauses here instead of playing over it", async () => {
  const routes = catchRoutes({
    "POST /api/v1/watch/s1/claim": () => [409, { error: "the playhead moved to another screen", code: "SUPERSEDED", reason: "superseded", owner_name: "Living Room" }],
  });
  const { remote, video, sent } = await caught(routes);
  assert.equal(sent("/claim").length, 1);
  assert.equal(remote.api.watchState.claimed, false);
  assert.equal(video.paused, true, "this screen paused");
  assert.equal(remote.elementById("watch-hold").textContent, "Playing on Living Room now");
  assert.notEqual(remote.elementById("toast-text").textContent, "Moved to this phone");
  assert.equal(sent("/progress").length, 0, "nothing is reported over the TV's lease");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("an event segment that is gone (the brain tore the generation down) resumes at the viewer's place once", async () => {
  const mse = fakeMse();
  const REMUX = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=0",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    offset_secs: 4355,
  };
  const playlist = '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n#EXTINF:2.0,\nev/1/0.m4s\n#EXTINF:2.0,\nev/1/1.m4s\n';
  let gone = true;
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX }],
    "GET /api/v1/watch/s1": () => [200, REMUX],
    "GET /api/v1/watch/s1/index.m3u8": () => [200, playlist],
    "GET /api/v1/watch/s1/ev/1/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/1/0.m4s": () => [200, "seg0"],
    "GET /api/v1/watch/s1/ev/1/1.m4s": () => (gone ? [404, { error: "not found" }] : [200, "seg1"]),
    "POST /api/v1/watch/s1/resume": (body) => {
      gone = false;
      return [200, { ...REMUX, start_secs: body.position_secs, offset_secs: body.position_secs }];
    },
  });
  const harness = watchRemote(routes, { globals: { MediaSource: mse.MediaSource, URL: mse.URL } });
  const { remote, video, sent } = harness;
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  mse.sources.at(-1).open();
  video.dispatch("loadedmetadata");
  video.paused = false;
  await sleep(60);
  const [resume] = sent("/resume");
  assert.ok(resume, "the vanished segment sent the player through /resume");
  assert.equal(sent("/resume").length, 1, "once, not a loop");
  assert.equal(sent("/1.m4s").length, 1, "no retry of a segment that can't come back");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Tonight's audience sheet: device lists don't rebuild it, arrows only move focus, and Enter or a tap chooses", async () => {
  const routes = { "POST /api/v1/devices/tv-1/audience": (body) => [200, { ok: true, audience: body.audience }] };
  const { remote, video, sent } = watchRemote(routes, { preset: { "velvet.viewers": JSON.stringify(["Sam", "Robin"]) } });
  const { api, sandbox } = remote;
  assert.equal(api.audienceRenderKey({ id: "tv-1", name: "Living Room" }, ["Sam", "Robin"], null), api.audienceRenderKey({ id: "tv-1", name: "Living Room" }, ["Robin", "Sam"], { kind: "everyone" }));
  assert.notEqual(api.audienceRenderKey({ id: "tv-1", name: "Living Room" }, ["Sam"], null), api.audienceRenderKey({ id: "tv-1", name: "Living Room" }, ["Sam"], { kind: "guest" }));

  await api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  const list = remote.elementById("audience-list");
  let builds = 0;
  let radios = [];
  list.replaceChildren = (...nodes) => {
    builds += 1;
    radios = nodes;
    for (const radio of nodes) radio.focus = () => { sandbox.document.activeElement = radio; };
  };
  list.querySelectorAll = () => radios;
  list.querySelector = () => radios.find((r) => r.getAttribute("aria-checked") === "true");
  list.contains = (node) => radios.includes(node);
  const sheet = remote.elementById("audience-sheet");
  sheet.showModal = () => { sheet.open = true; };
  remote.elementById("room-bar").dispatch("click");
  assert.equal(builds, 1);
  assert.equal(radios.length, 4, "Everyone, Sam, Robin, Guest night");

  // The TV's heartbeat brings the same room: nothing is rebuilt, focus stays put.
  sandbox.document.activeElement = radios[0];
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  assert.equal(builds, 1);
  assert.equal(sandbox.document.activeElement, radios[0]);

  // Arrows move focus only: nothing is sent, the sheet stays open.
  list.dispatch("keydown", { key: "ArrowDown", preventDefault() {} });
  assert.equal(sandbox.document.activeElement, radios[1]);
  assert.equal(radios[1].tabIndex, 0);
  assert.equal(radios[0].tabIndex, -1);
  list.dispatch("keydown", { key: "ArrowUp", preventDefault() {} });
  list.dispatch("keydown", { key: "ArrowUp", preventDefault() {} });
  assert.equal(sandbox.document.activeElement, radios[3], "wraps to Guest night");
  assert.equal(sent("/audience").length, 0, "moving through the choices changes nothing on the TV");
  assert.equal(sheet.open, true);

  // Enter or Space on a radio button is its click: that chooses.
  radios[1].dispatch("click");
  await settle();
  assert.deepEqual(sent("/audience")[0].body, { audience: { kind: "viewer", name: "Sam" } });
  assert.equal(builds, 2, "a real change rebuilds once");
  assert.equal(sandbox.document.activeElement, radios.find((r) => r.getAttribute("aria-checked") === "true"), "focus lands on the new choice");
});

test("a guest catch keeps its audience: from storage on load, and on the room bar once the TV sleeps", async () => {
  const fresh = loadRemoteHelpers({ preset: { "velvet.audience": JSON.stringify({ kind: "guest" }) } });
  assert.deepEqual(plain(fresh.api.watchState.audience), { kind: "guest" });
  assert.equal(loadRemoteHelpers({ preset: { "velvet.audience": "{nope" } }).api.watchState.audience, null);

  const guestSession = { ...SESSION, audience: { kind: "guest" } };
  const { remote, storage } = await caught(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: guestSession }],
    "POST /api/v1/progress": () => [200, { ok: true, applied: false, reason: "guest" }],
  }));
  assert.equal(storage.get("velvet.audience"), JSON.stringify({ kind: "guest" }));
  assert.equal(remote.elementById("room-bar-audience").textContent, "Guest night");
  // The TV sleeps: the brain decays its audience, but this phone is still saving nothing.
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, online: false, now_playing: null }] });
  assert.equal(remote.elementById("room-bar-audience").textContent, "Guest night");
  assert.equal(remote.elementById("room-bar-room").textContent, "Living Room");
  assert.equal(remote.elementById("watch-truth").textContent, "Same print · Guest night");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(remote.elementById("room-bar-audience").textContent, "Everyone", "back to the TV's own audience once the phone stops");
});

test("an event session: the paused feeder stops polling, Late-night audio restarts at the viewer, and a long pause resumes there", async () => {
  let clock = 1000;
  const mse = fakeMse();
  const REMUX = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=0",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    offset_secs: 4355,
    night_mix_available: true,
    night_mix: false,
  };
  const playlist = '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n#EXTINF:2.0,\nev/1/0.m4s\n';
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX }],
    "GET /api/v1/watch/s1": () => [200, REMUX],
    "GET /api/v1/watch/s1/index.m3u8": () => [200, playlist],
    "GET /api/v1/watch/s1/ev/1/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/1/0.m4s": () => [200, "seg0"],
    "POST /api/v1/watch/s1/audio": (body) => [200, { ...REMUX, night_mix: body.night, start_secs: body.position_secs, offset_secs: body.position_secs }],
    "POST /api/v1/watch/s1/resume": (body) => [200, { ...REMUX, start_secs: body.position_secs, offset_secs: body.position_secs }],
  });
  const harness = watchRemote(routes, { globals: { MediaSource: mse.MediaSource, URL: mse.URL, performance: { now: () => clock } } });
  const { remote, video, sent } = harness;
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  assert.equal(remote.api.watchState.lane.kind, "mse");
  mse.sources.at(-1).open();
  video.dispatch("loadedmetadata");
  await sleep(30);
  const polls = () => sent("/index.m3u8").length;
  assert.equal(polls(), 1);
  assert.equal(sent("/0.m4s").length, 1);

  // Playing, the event playlist is polled every 2 s.
  clock += 2500;
  await sleep(600);
  assert.equal(polls(), 2, "playing polls the growing playlist");

  // Paused: no poll, however long it sits.
  video.paused = true;
  video.dispatch("pause");
  clock += 60000;
  await sleep(700);
  assert.equal(polls(), 2, "a paused phone never polls, so an idle session stays parked");

  // Late-night audio: the brain restarts the event at the viewer's place; the offset maps it.
  video.currentTime = 30;
  remote.elementById("watch-audio").dispatch("click");
  assert.equal(sent("/audio").length, 0, "the chip opens the picker; it never switches blind");
  remote.elementById("watch-night").dispatch("click");
  await settle();
  const [audio] = sent("/audio");
  assert.deepEqual(audio.body, { night: true, position_secs: 4385 });
  assert.equal(remote.api.watchState.session.offset_secs, 4385);
  assert.equal(remote.api.watchState.pendingSeek, 0, "the new playlist starts at the viewer's place");
  mse.sources.at(-1).open();
  video.dispatch("loadedmetadata");
  await sleep(30);
  assert.equal(remote.api.watchState.pendingSeek, null);

  // A pause longer than the idle teardown: play goes through /resume at the title time.
  video.paused = true;
  video.currentTime = 12;
  remote.api.watchState.pausedAt = Date.now() - 61000;
  remote.elementById("watch-play").dispatch("click");
  await settle();
  const [resume] = sent("/resume");
  assert.deepEqual(resume.body, { position_secs: 4397 });
  assert.equal(remote.api.watchState.session.offset_secs, 4397);
  assert.equal(video.paused, true, "never calls play() before MediaSource buffers initial media (#75)");
  mse.sources.at(-1).open();
  await sleep(30);
  assert.equal(video.paused, false);

  const api = remote.api;
  const now = Date.now();
  assert.equal(api.needsResume(REMUX, now - 44000, now), false, "a short pause plays on");
  assert.equal(api.needsResume(REMUX, now - 46000, now), true, "15 s before the teardown it already resumes");
  assert.equal(api.needsResume(REMUX, now - 59000, now), true, "never racing the reaper at the edge");
  assert.equal(api.needsResume({ ...REMUX, playlist: "vod" }, 1, Date.now()), false, "a VOD playlist respawns on its own");
  assert.equal(api.needsResume(SESSION, 1, Date.now()), false, "the direct lane never idles out");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("polish: the copy and players follow the platform, the sleep chip knows films, and a failed catch frees the row", async () => {
  const { api } = loadRemoteHelpers();
  assert.deepEqual([IPHONE, IPAD, MAC, PIXEL, WINDOWS, {}].map(api.platformOf), ["ios", "ios", "macos", "android", "windows", "other"]);
  assert.deepEqual([IPHONE, IPAD, MAC, PIXEL, WINDOWS, {}].map(api.formFactorOf), ["phone", "tablet", "computer", "phone", "computer", "phone"]);
  assert.equal(api.formFactorOf({ userAgent: "Mozilla/5.0 (Linux; Android 15; SM-X910) AppleWebKit/537.36 Chrome/131.0 Safari/537.36" }), "tablet");
  assert.deepEqual(["phone", "tablet", "computer"].map(api.hereNoun), ["this phone", "this device", "this computer"]);
  const names = (platform) => plain(api.playersFor(platform).map((p) => p.name));
  assert.deepEqual(names("ios"), ["Infuse", "VLC"]);
  assert.deepEqual(names("macos"), ["Infuse", "VLC", "IINA"]);
  assert.deepEqual(names("android"), ["VLC"]);
  assert.deepEqual(names("windows"), ["VLC"]);
  assert.equal(api.openLabel(api.playersFor("macos"), null), "Open in Infuse / VLC / IINA");
  assert.equal(api.openLabel(api.playersFor("ios"), "iina"), "Open in Infuse / VLC", "a player this platform lacks is never remembered");
  assert.equal(api.openLabel(api.playersFor("ios"), "infuse"), "Open in Infuse");
  assert.equal(api.sleepChipValue({ step: "episode" }, 0, true), "End of film");
  assert.equal(api.sleepChipValue({ step: "episode" }, 0, false), "End of episode");
  assert.equal(api.nightMixNote({ lane: "direct" }), "Late-night audio isn’t available in direct playback");
  assert.equal(api.nightMixNote({ lane: "remux" }), "Late-night audio isn’t available for this print");

  // On a Mac: "this computer", a full-screen button, and the film's own sleep label.
  const movie = { ...SESSION, media_id: "movie:603", season: null, episode: null, title: "The Matrix", subtitle: null };
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: movie }],
    "GET /api/v1/watch/s1": () => [200, movie],
  });
  const harness = watchRemote(routes, { navigator: MAC });
  const { remote } = harness;
  let fullscreens = 0;
  remote.elementById("watch-stage").requestFullscreen = async () => { fullscreens += 1; };
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: { ...PLAYING, media_id: "movie:603", season: null, episode: null } }] });
  await settle();
  assert.equal(remote.elementById("catch-kicker").textContent, "Continue on this computer");
  assert.match(remote.elementById("catch-here").getAttribute("aria-label"), /^Continue on this computer\. /);
  remote.elementById("catch-here").dispatch("click");
  await settle();
  harness.video.dispatch("loadedmetadata");
  harness.video.dispatch("playing");
  await settle();
  assert.equal(remote.elementById("toast-text").textContent, "Moved to this computer");
  const button = remote.elementById("watch-fullscreen");
  assert.equal(button.hidden, false);
  button.dispatch("click");
  assert.equal(fullscreens, 1);
  for (let i = 0; i < 4; i++) remote.elementById("watch-sleep").dispatch("click");
  assert.equal(remote.elementById("watch-sleep-value").textContent, "End of film");
  assert.equal(remote.elementById("watch-audio").getAttribute("aria-label"), "Audio: Standard. Late-night audio isn’t available in direct playback");
  remote.elementById("watch-audio").dispatch("click");
  assert.equal(remote.elementById("toast-text").textContent, "Late-night audio isn’t available in direct playback");
  remote.elementById("watch-stop").dispatch("click");
  await settle();

  // On an iPhone: "this phone", no full-screen button, Infuse and VLC only.
  const phone = await caught(catchRoutes(), { navigator: IPHONE });
  assert.equal(phone.remote.elementById("catch-kicker").textContent, "Continue on this phone");
  assert.equal(phone.remote.elementById("watch-fullscreen").hidden, true);
  assert.equal(phone.remote.elementById("watch-open-label").textContent, "Open in Infuse / VLC");
  phone.remote.elementById("watch-stop").dispatch("click");
  await settle();

  // A failed catch: the row is tappable again in the same render, not on the next tick.
  const stale = watchRemote(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [409, { error: "stale", code: "STALE", state: "stale", diff: [] }],
  }));
  await stale.remote.api.connect();
  stale.remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  const row = stale.remote.elementById("catch-here");
  row.dispatch("click");
  await settle();
  assert.equal(stale.remote.api.watchState.busy, false);
  assert.equal(row.disabled, false);
});

test("the watch-here styles: quiet champagne lamplight chrome, no card glow, the turned stage's insets, and dimming that never reaches Search or the player", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.ok(css.includes('.app[data-here="true"] { --media-accent: rgb(233 218 187 / 0.82) !important; }'));
  assert.match(css, /\.app\[data-here="true"\] \.now,\s*\.app\[data-here="true"\] \.now\[data-active="true"\] \{ border-color: transparent; box-shadow: none; \}/);
  assert.match(css, /\.app\[data-here="true"\] #watch-scrub::-webkit-slider-thumb \{ box-shadow: 0 0 0 3px rgb\(233 218 187 \/ 0\.22\); \}/);
  assert.doesNotMatch(css, /\.watch-disc\s*\{[^}]*var\(--accent\)/s, "play reticle over video must stay Quiet Champagne, never red --accent");
  assert.doesNotMatch(css, /\.watch-fs-play\s*\{[^}]*var\(--accent\)/s, "fullscreen play reticle must stay Quiet Champagne, never red --accent");
  assert.ok(css.includes("html.watch-rotated, body.watch-rotated { overflow: hidden; }"));
  assert.match(css, /\.watch\[data-rotate="90"\] \.watch-upright \{\s*top: calc\(env\(safe-area-inset-right, 0px\) \+ 10px\);\s*right: calc\(env\(safe-area-inset-bottom, 0px\) \+ 10px\);/);
  assert.match(css, /\.watch\[data-rotate="270"\] \.watch-upright \{\s*top: calc\(env\(safe-area-inset-left, 0px\) \+ 10px\);\s*right: calc\(env\(safe-area-inset-top, 0px\) \+ 10px\);/);
  // Dimming for a sleeping TV is scoped to TV-bound controls; Search and the phone's own player stay lit.
  const dims = [...css.matchAll(/\.app\[data-ready="false"\] ([^,{]+)/g)].map((m) => m[1].trim());
  assert.deepEqual(dims, [".dpad", ".velvet-pad", ".cluster [data-dpad]", "#now-live .transport", "#now-live .scrub", "#now-live .now-next", ".dpad"]);
});

/* ---------- Wave 3A: local-first recall, connections, Tonight ---------- */

const w3aJsonReply = (body, { status = 200, delayMs = 0 } = {}) => new Promise((resolve) => {
  setTimeout(() => resolve({
    ok: status >= 200 && status < 300,
    status,
    headers: { get: () => "application/json" },
    json: async () => body,
  }), delayMs);
});
const w3aSettle = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));
/** Waits for an observable state instead of a guessed delay; the ceiling only bounds a real failure. */
const w3aUntil = async (what, ready, ceilingMs = 10_000) => {
  const deadline = performance.now() + ceilingMs;
  while (!ready()) {
    if (performance.now() > deadline) assert.fail(`timed out waiting for ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 1));
  }
};

const VILLENEUVE = { role: "directed_by", kind: "person", id: "tmdb:person:137427", name: "Denis Villeneuve", titles: 6 };

test("search paints local recall first, then appends provider hits without moving a row", async () => {
  const calls = [];
  const fetchImpl = (url) => {
    calls.push(String(url));
    if (String(url).startsWith("/api/v1/recall")) {
      // Recall answers after the provider here; local rows must still lead.
      return w3aJsonReply({
        query: "villeneuve",
        works: [
          { id: "movie:329865", kind: "movie", title: "Arrival", year: 2016 },
          { id: "work:12", kind: "movie", title: "Dune: Part Two", year: 2024, ids: { tmdb: 693134 } },
        ],
        entities: [VILLENEUVE, { role: "bogus", kind: "person", id: "x", name: "Nobody" }],
        elapsed_us: 900,
      }, { delayMs: 40 });
    }
    return w3aJsonReply([
      { id: "movie:693134", kind: "movie", title: "Dune: Part Two" },
      { id: "movie:438631", kind: "movie", title: "Dune" },
      { id: "movie:329865", kind: "movie", title: "Arrival" },
    ]);
  };
  const remote = loadRemoteHelpers({ fetchImpl });
  remote.elementById("search-input").value = "villeneuve";
  remote.api.runSearch();
  await w3aSettle(120);
  assert.ok(calls[0].startsWith("/api/v1/recall?q=villeneuve"), calls[0]);
  assert.ok(calls[1].startsWith("/api/v1/search?q=villeneuve"), calls[1]);
  const view = plain(remote.api.searchView);
  assert.deepEqual(view.ids, ["movie:329865", "work:12", "movie:438631"]);
  assert.deepEqual(view.hops, ["Denis Villeneuve"]);
  assert.equal(remote.elementById("search-status").textContent, "3 results");
  assert.equal(remote.elementById("search-hops").hidden, false);
});

test("an older brain without /recall still searches, and a failed provider keeps local rows", async () => {
  const older = loadRemoteHelpers({
    fetchImpl: (url) => (String(url).startsWith("/api/v1/recall")
      ? w3aJsonReply({ error: "not found" }, { status: 404 })
      : w3aJsonReply([{ id: "movie:438631", kind: "movie", title: "Dune" }])),
  });
  older.elementById("search-input").value = "dune";
  older.api.runSearch();
  await w3aSettle();
  assert.deepEqual(plain(older.api.searchView).ids, ["movie:438631"]);
  assert.equal(older.elementById("search-status").textContent, "1 result");

  const offline = loadRemoteHelpers({
    fetchImpl: (url) => (String(url).startsWith("/api/v1/recall")
      ? w3aJsonReply({ query: "arr", works: [{ id: "movie:329865", kind: "movie", title: "Arrival" }], entities: [] })
      : w3aJsonReply({ error: "rate limited" }, { status: 429 })),
  });
  offline.elementById("search-input").value = "arr";
  offline.api.runSearch();
  await w3aSettle();
  assert.deepEqual(plain(offline.api.searchView).ids, ["movie:329865"]);
  assert.equal(offline.elementById("search-status").textContent, "1 result · Couldn’t search further.");
  assert.equal(offline.elementById("search-retry").hidden, false);
});

test("mergeSearchResults keeps local order and dedupes ids and TMDb aliases", () => {
  const { api } = loadRemoteHelpers();
  const merged = plain(api.mergeSearchResults(
    [
      { id: "work:12", kind: "movie", ids: { tmdb: 693134 } },
      { id: "al:154587", kind: "anime", ids: { tmdb: 209867 } },
      { id: "series:1399", kind: "series" },
    ],
    [
      { id: "movie:693134", kind: "movie" },
      { id: "series:209867", kind: "series" },
      { id: "series:1399", kind: "series" },
      { id: "movie:1", kind: "movie" },
      null,
      { kind: "movie" },
    ],
  ));
  assert.deepEqual(merged.map((i) => i.id), ["work:12", "al:154587", "series:1399", "movie:1"]);
  assert.deepEqual(plain(api.mergeSearchResults(null, undefined)), []);
});

test("connectionChips keep the brain's order, drop thin or unknown nodes, and cap at five", () => {
  const { api } = loadRemoteHelpers();
  const chips = plain(api.connectionChips([
    VILLENEUVE,
    { role: "scored_by", kind: "person", id: "tmdb:person:947", name: "Hans Zimmer", titles: 9 },
    { role: "shot_by", kind: "person", id: "tmdb:person:1", name: "One-Off", titles: 1 },
    { role: "produced_by", kind: "studio", id: "tmdb:company:923", name: "Legendary", titles: 14 },
    VILLENEUVE,
    { role: "in_collection", kind: "collection", id: "tmdb:collection:726871", name: "Dune Collection", titles: 2 },
    { role: "directed_by", kind: "series", id: "movie:1", name: "Not a node", titles: 5 },
    { role: "created_by", kind: "person", id: "tmdb:person:2", name: "Fifth", titles: 3 },
    { role: "shot_by", kind: "person", id: "tmdb:person:3", name: "Sixth", titles: 4 },
  ]));
  assert.deepEqual(chips.map((c) => c.name), ["Denis Villeneuve", "Hans Zimmer", "Legendary", "Dune Collection", "Fifth"]);
  assert.deepEqual(chips.map((c) => c.caption), ["DIRECTED BY", "MUSIC BY", "STUDIO", "PART OF", "CREATED BY"]);
  assert.equal(chips[0].noun, "Director");
  assert.deepEqual(plain(api.connectionChips("nope")), []);
  assert.deepEqual(plain(api.entityHops([VILLENEUVE, VILLENEUVE, { ...VILLENEUVE, id: "b" }, { ...VILLENEUVE, id: "c" }, { ...VILLENEUVE, id: "d" }])).length, 3);
});

test("Connection Sheet paints local works first, then settles into the brain's canonical order", async () => {
  const calls = [];
  const fetchImpl = (url) => {
    calls.push(String(url));
    if (String(url).includes("local=1")) {
      return w3aJsonReply({ ...VILLENEUVE, items: [{ id: "movie:329865", kind: "movie", title: "Arrival" }], total: 1, watched: 1, summary: "1 film · 1 watched", enriched: false });
    }
    return w3aJsonReply({
      ...VILLENEUVE,
      items: [
        { id: "movie:693134", kind: "movie", title: "Dune: Part Two" },
        { id: "movie:329865", kind: "movie", title: "Arrival" },
        { id: "movie:335984", kind: "movie", title: "Blade Runner 2049" },
      ],
      total: 3,
      watched: 1,
      summary: "3 films · 1 watched",
      enriched: true,
    });
  };
  const remote = loadRemoteHelpers({ fetchImpl });
  const [conn, zimmer] = plain(remote.api.connectionChips([VILLENEUVE, { role: "scored_by", kind: "person", id: "tmdb:person:947", name: "Hans Zimmer", titles: 9 }]));
  remote.api.openConnection(conn, { strip: [conn, zimmer], origin: { title: "Dune: Part Two", mediaId: "movie:693134", kind: "movie", ids: null } });
  await w3aUntil("the canonical wall", () => remote.elementById("connection-summary").textContent === "3 films · 1 watched");
  assert.equal(calls[0], "/api/v1/connections/person/tmdb%3Aperson%3A137427?role=directed_by&local=1");
  assert.equal(calls[1], "/api/v1/connections/person/tmdb%3Aperson%3A137427?role=directed_by");
  const view = plain(remote.api.wallView);
  assert.equal(view.name, "Denis Villeneuve");
  // Newest first, as the brain sent it; the local paint does not pin Arrival to the top.
  assert.deepEqual(view.ids, ["movie:693134", "movie:329865", "movie:335984"]);
  // The strip keeps every chip, the open one included, in the brain's order.
  assert.deepEqual(view.strip, ["Denis Villeneuve", "Hans Zimmer"]);
  assert.equal(view.active, 0);
  assert.equal(remote.elementById("connection-summary").textContent, "3 films · 1 watched");
  assert.equal(remote.elementById("connection-role").textContent, "From Dune: Part Two");
});

const villeneuveWall = ({ fullGate = null } = {}) => (url) => {
  const u = String(url);
  if (u.startsWith("/api/v1/connections/") && u.includes("local=1")) {
    return w3aJsonReply({ ...VILLENEUVE, items: [{ id: "movie:329865", kind: "movie", title: "Arrival" }], summary: "1 film" });
  }
  if (u.startsWith("/api/v1/connections/")) {
    const reply = () => w3aJsonReply({
      ...VILLENEUVE,
      items: [
        { id: "movie:693134", kind: "movie", title: "Dune: Part Two" },
        { id: "movie:329865", kind: "movie", title: "Arrival" },
        { id: "movie:335984", kind: "movie", title: "Blade Runner 2049" },
      ],
      summary: "3 films",
    });
    return fullGate ? fullGate.then(reply) : reply();
  }
  if (u.endsWith("/connections")) return w3aJsonReply([VILLENEUVE]);
  return w3aJsonReply({ id: "movie:335984", kind: "movie", title: "Blade Runner 2049" });
};

test("the canonical reorder reuses painted tiles and keeps scroll and keyboard focus", async () => {
  // The full answer stays held until the local paint has been inspected.
  const { promise: fullGate, resolve: releaseFull } = Promise.withResolvers();
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: villeneuveWall({ fullGate }) });
  const [conn] = plain(remote.api.connectionChips([VILLENEUVE]));
  remote.api.openConnection(conn);
  const grid = remote.elementById("connection-grid");
  await w3aUntil("the local paint", () => grid.children.length > 0);
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:329865"]);
  const arrival = grid.children[0];
  const arrivalButton = arrival.children[0];
  arrivalButton.focus();
  const body = remote.elementById("connection-sheet").querySelector(".sheet-body");
  body.scrollTop = 240;
  releaseFull();
  await w3aUntil("the canonical reorder", () => grid.children.length > 1);
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:693134", "movie:329865", "movie:335984"]);
  assert.equal(grid.children[1], arrival, "the painted Arrival tile is moved, not rebuilt");
  assert.equal(body.scrollTop, 240);
  assert.equal(remote.focused(), arrivalButton, "keyboard focus survives the reorder");
});

const ZIMMER = { role: "scored_by", kind: "person", id: "tmdb:person:947", name: "Hans Zimmer", titles: 9 };
const DUNE_ORIGIN = { title: "Dune: Part Two", mediaId: "movie:693134", kind: "movie", ids: null };

test("Connection Sheet strip is a stable tablist: tapping a chip switches the wall without moving any chip", async () => {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: villeneuveWall() });
  const [conn, zim] = plain(remote.api.connectionChips([VILLENEUVE, ZIMMER]));
  remote.api.openConnection(conn, { strip: [conn, zim], origin: DUNE_ORIGIN });
  const row = remote.elementById("connection-siblings");
  const names = () => row.children.map((chip) => chip.children[1].textContent);
  const selected = () => row.children.map((chip) => chip.getAttribute("aria-selected"));
  assert.equal(row.hidden, false);
  assert.deepEqual(names(), ["Denis Villeneuve", "Hans Zimmer"]);
  assert.deepEqual(selected(), ["true", "false"]);
  assert.deepEqual(row.children.map((chip) => chip.getAttribute("role")), ["tab", "tab"]);
  assert.deepEqual(row.children.map((chip) => chip.tabIndex), [0, -1]);
  const originKeys = plain(remote.api.wallView).originKeys;
  assert.ok(originKeys.length > 0);
  row.children[1].focus();
  row.children[1].dispatch("click");
  const view = plain(remote.api.wallView);
  assert.equal(view.name, "Hans Zimmer");
  assert.equal(view.active, 1);
  assert.deepEqual(view.strip, ["Denis Villeneuve", "Hans Zimmer"]);
  assert.deepEqual(names(), ["Denis Villeneuve", "Hans Zimmer"], "the chips never reshuffle");
  assert.deepEqual(selected(), ["false", "true"]);
  assert.deepEqual(row.children.map((chip) => chip.tabIndex), [-1, 0]);
  assert.equal(view.origin, "Dune: Part Two", "the origin outlives a switch");
  assert.deepEqual(view.originKeys, originKeys);
  assert.equal(remote.elementById("connection-role").textContent, "From Dune: Part Two");
  assert.equal(remote.elementById("connection-heading").textContent, "Hans Zimmer");
  assert.equal(remote.focused(), row.children[1], "focus stays on the chip you chose");
  assert.equal(remote.elementById("connection-grid").getAttribute("aria-label"), "Titles by Hans Zimmer");
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  assert.match(html, /id="connection-siblings"[^>]*role="tablist"/);
  assert.match(html, /id="connection-grid"[^>]*role="tabpanel"/);
});

test("Connection Sheet tabs rove with Left and Right, wrapping, and switch as focus moves", async () => {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: villeneuveWall() });
  const legendary = { role: "produced_by", kind: "studio", id: "tmdb:company:923", name: "Legendary", titles: 14 };
  const [conn, zim, studio] = plain(remote.api.connectionChips([VILLENEUVE, ZIMMER, legendary]));
  remote.api.openConnection(conn, { strip: [conn, zim, studio], origin: DUNE_ORIGIN });
  const row = remote.elementById("connection-siblings");
  row.children[0].focus();
  row.dispatch("keydown", { key: "ArrowRight" });
  assert.equal(plain(remote.api.wallView).name, "Hans Zimmer");
  assert.equal(remote.focused(), row.children[1]);
  row.dispatch("keydown", { key: "ArrowLeft" });
  row.dispatch("keydown", { key: "ArrowLeft" });
  assert.equal(plain(remote.api.wallView).name, "Legendary", "Left from the first tab wraps to the last");
  assert.equal(remote.focused(), row.children[2]);
  assert.deepEqual(row.children.map((chip) => chip.getAttribute("aria-selected")), ["false", "false", "true"]);
  assert.deepEqual(plain(remote.api.wallView).strip, ["Denis Villeneuve", "Hans Zimmer", "Legendary"]);
});

test("a work connection can be 'more like' a title: similar_to and kind work load and read well", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: (url) => {
      calls.push(String(url));
      const summary = String(url).includes("local=1") ? null : "1 film";
      return w3aJsonReply({ items: [{ id: "movie:438631", kind: "movie", title: "Dune" }], summary });
    },
  });
  const similar = { role: "similar_to", kind: "work", id: "movie:693134", name: "Dune: Part Two", titles: 8 };
  const [villeneuve, more] = plain(remote.api.connectionChips([VILLENEUVE, similar, { ...similar, role: "similar_to", kind: "film", id: "x" }]));
  assert.equal(more.role, "similar_to");
  assert.equal(more.kind, "work");
  assert.equal(more.caption, "MORE LIKE");
  remote.api.openConnection(more, { strip: [villeneuve, more], origin: DUNE_ORIGIN });
  await w3aUntil("the full wall", () => remote.elementById("connection-summary").textContent === "1 film");
  assert.equal(calls[0], "/api/v1/connections/work/movie%3A693134?role=similar_to&local=1");
  assert.equal(remote.elementById("connection-heading").textContent, "More like Dune: Part Two");
  assert.equal(remote.elementById("connection-grid").getAttribute("aria-label"), "Titles similar to Dune: Part Two");
  assert.deepEqual(plain(remote.api.wallView).ids, ["movie:438631"]);
  assert.equal(plain(remote.api.wallView).active, 1);
  const row = remote.elementById("connection-siblings");
  assert.equal(row.children[1].getAttribute("aria-selected"), "true");
});

test("a Connection Sheet poster opens Title Detail, and its crew chip hops back to a wall", async () => {
  const calls = [];
  const wallFetch = villeneuveWall();
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: (url) => { calls.push(String(url)); return wallFetch(url); } });
  const [conn] = plain(remote.api.connectionChips([VILLENEUVE]));
  remote.api.openConnection(conn);
  const wallSheet = remote.elementById("connection-sheet");
  const titleSheet = remote.elementById("title-sheet");
  const grid = remote.elementById("connection-grid");
  await w3aUntil("the canonical wall", () => grid.children.length === 3);
  const blade = grid.children.find((li) => li.dataset.id === "movie:335984");
  blade.children[0].dispatch("click");
  // Detail, not playback: the living room keeps playing.
  assert.equal(titleSheet.open, true);
  assert.equal(wallSheet.open, true);
  await w3aUntil("the title's crew chips", () => remote.elementById("title-connections").children.length > 0);
  await settle();
  assert.ok(calls.includes("/api/v1/media/movie%3A335984"), calls.join("\n"));
  assert.ok(!(remote.socket?.sent ?? []).some((m) => /play/.test(m?.type ?? m?.cmd ?? "")));
  // Title → Connection: the wall beneath comes forward with the new node.
  remote.api.openConnection({ ...conn, name: "Denis Villeneuve" }, { origin: { mediaId: "movie:335984", kind: "movie", ids: null } });
  assert.equal(titleSheet.open, false);
  assert.equal(wallSheet.open, true);
});

test("clearing search also clears its Entity Hops", async () => {
  const remote = loadRemoteHelpers({
    fetchImpl: (url) => (String(url).startsWith("/api/v1/recall")
      ? w3aJsonReply({ query: "villeneuve", works: [], entities: [VILLENEUVE] })
      : w3aJsonReply([])),
  });
  remote.elementById("search-input").value = "villeneuve";
  remote.api.runSearch();
  await w3aSettle();
  assert.deepEqual(plain(remote.api.searchView).hops, ["Denis Villeneuve"]);
  assert.equal(remote.elementById("search-hops").hidden, false);
  remote.elementById("search-input").value = "v";
  remote.api.runSearch();
  assert.deepEqual(plain(remote.api.searchView).hops, []);
  assert.equal(remote.elementById("search-hops").hidden, true);
});

test("a list whose source is down says so; a Brain that cannot be reached keeps its own message", async () => {
  let reply = () => w3aJsonReply({ error: "list source failed", code: "UPSTREAM_ERROR" }, { status: 502 });
  const remote = loadRemoteHelpers({ fetchImpl: () => reply() });
  await remote.api.loadFeed("trakt_watched_movies");
  assert.equal(remote.elementById("browse-status").textContent, "This list isn’t available right now.");
  assert.equal(remote.elementById("browse-retry").hidden, false);
  // A proxy's bare 502 means the Brain itself did not answer.
  reply = () => w3aJsonReply({}, { status: 502 });
  await remote.api.loadFeed("trakt_watched_movies");
  assert.equal(remote.elementById("browse-status").textContent, "Couldn’t reach your Velvet Brain for this shelf.");
});

test("a tight Ends Before budget with no fits shows the calm Tonight copy and Under 95", async () => {
  const remote = loadRemoteHelpers({ fetchImpl: () => w3aJsonReply({ items: [], has_more: false }) });
  remote.api.renderShelfGroups(remote.api.shelfGroupsFor("movies", [
    { id: "tonight:ends_before:movies", label: "Ends Before 11 PM", section: "movies", group: "list" },
    { id: "tonight:under95:movies", label: "Under 95 Minutes", section: "movies", group: "list" },
  ]));
  await remote.api.loadFeed("tonight:fits:movies:45");
  assert.equal(remote.elementById("browse-status").textContent, "Nothing ends before 11 tonight · Try Under 95 Minutes.");
  assert.equal(remote.elementById("browse-alt").hidden, false);
  await remote.api.loadFeed("trending_movies");
  assert.equal(remote.elementById("browse-status").textContent, "Nothing on this shelf yet. Fresh picks arrive from your Velvet Brain in a moment.");
  assert.equal(remote.elementById("browse-alt").hidden, true);
});

test("endsBeforeBudget and the Tonight feed match velvet-proto's arithmetic", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.endsBeforeBudget(20 * 60 + 47, 23 * 60), 120);
  assert.equal(api.endsBeforeBudget(21 * 60, 24 * 60), 170);
  assert.equal(api.endsBeforeBudget(22 * 60, 30), 140);
  assert.equal(api.endsBeforeBudget(22 * 60 + 40, 23 * 60), null);
  assert.equal(api.endsBeforeBudget(23 * 60 + 30, 23 * 60), null);
  assert.equal(api.endsBeforeBudget(6 * 60, 23 * 60), 600);
  // Past midnight still counts as the same evening.
  assert.equal(api.endsBeforeBudget(30, 90), 50);
  assert.equal(api.endsBeforeBudget(0, 24 * 60), null);
  assert.equal(api.tonightFeedFor(23 * 60, 20 * 60 + 47), "tonight:fits:movies:120");
  assert.equal(api.tonightFeedFor(22 * 60 + 30, 20 * 60 + 47), "tonight:fits:movies:90");
  assert.equal(api.tonightFeedFor(23 * 60, 22 * 60 + 45), null);
});

test("Tonight reason lines say why each poster fits tonight, in one short line", () => {
  const { api } = loadRemoteHelpers();
  const evening = 20 * 60 + 47;
  assert.equal(api.tonightReason("tonight:fits:movies:120", { runtime_mins: 116 }, evening), "Ends at 10:43 PM");
  assert.equal(api.tonightReason("tonight:under95:movies", { runtime_mins: 88 }, evening), "Runs 1h 28m");
  assert.equal(api.tonightReason("tonight:miniseries:tv", { run: { episodes: 6, total_mins: 312 } }, evening), "6 episodes · 5h 12m");
  assert.equal(api.tonightReason("tonight:miniseries:tv", { run: { episodes: 1, total_mins: 0 } }, evening), "1 episode");
  assert.equal(api.tonightReason("tonight:fits:movies:120", {}, evening), null);
  assert.equal(api.tonightReason("trending_movies", { runtime_mins: 116 }, evening), null);
  assert.equal(api.formatClockMins(0), "12:00 AM");
  assert.equal(api.formatClockMins(12 * 60), "12:00 PM");
  assert.equal(api.formatClockMins(24 * 60 + 30), "12:30 AM");
});

test("Browse leads Movies with a Tonight chip of lights-out picks when the brain offers it", () => {
  const { api } = loadRemoteHelpers();
  const cats = [
    { id: "trending_movies", label: "Trending", section: "movies", group: "trending" },
    { id: "tonight:ends_before:movies", label: "Ends Before 11 PM", section: "movies", group: "list" },
    { id: "tonight:under95:movies", label: "Under 95 Minutes", section: "movies", group: "list" },
    { id: "list:movie:top_rated", label: "Top Rated", section: "movies", group: "list" },
    { id: "tonight:miniseries:tv", label: "One-Weekend Miniseries", section: "tv", group: "list" },
  ];
  const movies = plain(api.shelfGroupsFor("movies", cats));
  assert.deepEqual(movies.map((g) => g.key), ["tonight", "trending", "list"]);
  assert.equal(movies[0].label, "Tonight");
  assert.deepEqual(movies[0].chips.map((c) => c.label), ["9:00 PM", "10:00 PM", "10:30 PM", "11:00 PM", "11:30 PM", "Midnight", "Off", "Custom…"]);
  assert.deepEqual(movies[0].chips.map((c) => c.id), ["lights:1260", "lights:1320", "lights:1350", "lights:1380", "lights:1410", "lights:0", "lights:off", "lights:custom"]);
  assert.equal(movies[0].defaultChip, "lights:1380");
  // The Ends Before list folds into Tonight; the other time lenses stay in Lists.
  assert.deepEqual(movies[2].chips.map((c) => c.id), ["tonight:under95:movies", "list:movie:top_rated"]);
  assert.equal(plain(api.shelfGroupsFor("movies", cats, { lightsOut: 0 }))[0].defaultChip, "lights:0");
  assert.equal(plain(api.shelfGroupsFor("movies", cats, { lightsOut: 1440 }))[0].defaultChip, "lights:0");
  assert.equal(plain(api.shelfGroupsFor("movies", cats, { lightsOut: null }))[0].defaultChip, "lights:off");
  assert.equal(plain(api.shelfGroupsFor("movies", cats, { lightsOut: 999 }))[0].defaultChip, "lights:1380");
  const tv = plain(api.shelfGroupsFor("tv", cats));
  assert.deepEqual(tv.map((g) => g.key), ["trending", "list"]);
  assert.deepEqual(tv[1].chips.map((c) => c.label), ["One-Weekend Miniseries"]);
});

test("playback failures show TorBox's limit on the phone for the selected TV", async () => {
  const remote = loadRemoteHelpers();
  const { api } = remote;
  await api.connect();
  const { device } = skipFixture();
  reportPlayback(remote, device, null);
  remote.socket.receive({ type: "playback_failed", device_id: "another-tv", code: "TORBOX_MONTHLY_LIMIT" });
  const toast = remote.elementById("toast-text");
  assert.equal(toast.textContent, "");
  remote.socket.receive({ type: "playback_failed", device_id: device.device_id, code: "TORBOX_MONTHLY_LIMIT" });
  assert.equal(toast.textContent, "TorBox has reached its monthly download limit.");
  assert.equal(api.codedPlaybackMessage({ codedMessage: "Wait for the provider." }), "Wait for the provider.");
  assert.equal(api.codedPlaybackMessage(new Error("HTTP 502")), null);
});

test("phone title detail appends trusted provenance and clears withheld scores", () => {
  const { api } = loadRemoteHelpers();
  const title = api.titleFromItem({ id: "al:1", kind: "anime", rating: 8.6, rating_source: "anilist" });
  assert.equal(api.titleScore(title), "★\u00A08.6");
  assert.equal(api.titleScore(title, true), "★\u00A08.6\u00A0·\u00A0AniList");
  const withheld = api.mergeTitle(title, { id: "al:1", kind: "anime", rating_source: "anilist" });
  assert.equal(api.titleScore(withheld, true), null);
  const tmdb = api.titleFromItem({ id: "movie:1", rating: 8.7, rating_source: "tmdb" });
  assert.equal(api.titleScore(tmdb, true), "★\u00A08.7\u00A0·\u00A0TMDb");
  const unknown = api.titleFromItem({ id: "movie:1", rating: 8.7, rating_source: "custom" });
  assert.equal(api.titleScore(unknown, true), "★\u00A08.7");
});

test("TorBox monthly limit has a clear message and preserves the recovery hint", async () => {
  const { api } = loadRemoteHelpers({
    fetchImpl: async () => ({
      ok: false, status: 429,
      json: async () => ({ code: "TORBOX_MONTHLY_LIMIT", error: "MONTHLY_LIMIT", hint: "Try another source or wait for your TorBox allowance to reset." }),
    }),
  });
  await assert.rejects(api.getJson("/api/v1/streams/play"), (err) => {
    assert.equal(err.message, "TorBox has reached its monthly download limit.");
    assert.equal(err.hint, "Try another source or wait for your TorBox allowance to reset.");
    return true;
  });
});

/* ---------- Phone Remote: Choose Source sheet, household Lights Out, Connection strip ---------- */

const printsCandidates = [
  { id: "c1", raw_title: "Dune.Part.Two.2024.2160p", size_bytes: 40e9, cached: true, parsed: { resolution: 2160, hdr: "DV" } },
  { id: "c2", raw_title: "Dune.Part.Two.2024.1080p", size_bytes: 9e9, parsed: { resolution: 1080 } },
];

function printsFetch(calls = []) {
  return (url, init = {}) => {
    calls.push({ url: String(url), init });
    if (String(url) === "/api/v1/streams/resolve") return w3aJsonReply({ candidates: printsCandidates, auto_play: { id: "c1" } });
    return w3aJsonReply({});
  };
}

test("Choose Source is its own sheet over Title Detail, never the old drawer, and never scrolls the page", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: printsFetch(calls), globals: {} });
  const { api } = remote;
  const title = api.titleFromItem({ id: "movie:693134", kind: "movie", title: "Dune: Part Two" });
  let scrolled = 0;
  for (const id of ["title-sheet", "prints-sheet", "print-list", "prints-status", "title-sources"]) {
    remote.elementById(id).scrollIntoView = () => { scrolled++; };
  }
  api.openTitle(title);
  const titleSheet = remote.elementById("title-sheet");
  const printsSheet = remote.elementById("prints-sheet");
  assert.equal(titleSheet.open, true);
  assert.equal(printsSheet.open, false);
  // A movie gets a secondary Choose Source button under Play; it opens the sheet above Title Detail.
  remote.elementById("title-sources").dispatch("click");
  assert.equal(printsSheet.open, true);
  assert.equal(titleSheet.open, true, "Title Detail stays open beneath");
  await w3aSettle(40);
  assert.equal(calls.filter((c) => c.url === "/api/v1/streams/resolve").length, 1);
  const list = remote.elementById("print-list");
  assert.equal(list.children.length, 2);
  assert.equal(remote.elementById("prints-status").textContent, "2 prints, best first");
  assert.equal(scrolled, 0, "no scrollIntoView anywhere");
  // Reopening always re-resolves, so the list can never belong to something else.
  printsSheet.close();
  await w3aSettle(10);
  assert.equal(list.children.length, 0, "closing drops the list");
  remote.elementById("title-sources").dispatch("click");
  await w3aSettle(40);
  assert.equal(calls.filter((c) => c.url === "/api/v1/streams/resolve").length, 2);
});

test("the episode row's source button opens Choose Source for that episode", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: printsFetch(calls) });
  const { api } = remote;
  const title = api.titleFromItem({ id: "al:154587", kind: "anime", title: "Frieren" });
  api.openTitle(title);
  const [part] = plain(api.seasonPillsFromWork({ spine: [{ work_id: 7, media_id: "al:154587", label: "Season 1", title: "Frieren", year: 2023, entity_kind: "cour" }] }));
  const ep = api.episodeFromUnit({ unit: 4 }, part);
  api.appendEpisodes([ep]);
  const row = remote.elementById("episode-list").children[0];
  const button = row.children[1];
  assert.equal(button.getAttribute("aria-label"), "Choose source for E04");
  let scrolled = 0;
  row.scrollIntoView = button.scrollIntoView = remote.elementById("prints-sheet").scrollIntoView = () => { scrolled++; };
  button.dispatch("click");
  assert.equal(remote.elementById("prints-sheet").open, true);
  assert.equal(api.detailView().selectedKey, ep.key);
  assert.equal(remote.elementById("prints-target").textContent, "Season 1 · E04");
  await w3aSettle(40);
  const resolve = calls.find((c) => c.url === "/api/v1/streams/resolve");
  assert.equal(JSON.parse(resolve.init.body).episode, 4);
  assert.equal(scrolled, 0);
});

test("closing Choose Source aborts the lookup, and closing Title Detail closes the sheet above it", async () => {
  const signals = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: (url, init = {}) => {
      if (String(url) === "/api/v1/streams/resolve") {
        signals.push(init.signal);
        return new Promise(() => {}); // never answers
      }
      return w3aJsonReply({});
    },
  });
  const { api } = remote;
  api.openTitle(api.titleFromItem({ id: "movie:1", kind: "movie", title: "Dune" }));
  remote.elementById("title-sources").dispatch("click");
  await w3aSettle(10);
  assert.equal(signals.length, 1);
  assert.equal(signals[0].aborted, false);
  remote.elementById("prints-sheet").close();
  await w3aSettle(10);
  assert.equal(signals[0].aborted, true, "the in-flight lookup is aborted on close");
  remote.elementById("title-sources").dispatch("click");
  await w3aSettle(10);
  assert.equal(remote.elementById("prints-sheet").open, true);
  remote.elementById("title-sheet").close();
  await w3aSettle(10);
  assert.equal(remote.elementById("prints-sheet").open, false, "Title Detail closing takes Choose Source with it");
});

test("returnToRemote closes Choose Source along with Title Detail", async () => {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: printsFetch() });
  const { api } = remote;
  api.openTitle(api.titleFromItem({ id: "movie:1", kind: "movie", title: "Dune" }));
  remote.elementById("title-sources").dispatch("click");
  assert.equal(remote.elementById("prints-sheet").open, true);
  api.returnToRemote();
  await w3aSettle(750);
  assert.equal(remote.elementById("prints-sheet").open, false);
  assert.equal(remote.elementById("title-sheet").open, false);
});

test("no i-layers reference remains; sources use the film-frame sprocket icon", () => {
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const js = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  for (const [name, text] of [["index.html", html], ["app.js", js], ["styles.css", css]]) {
    assert.ok(!text.includes("i-layers"), `${name} still mentions i-layers`);
  }
  assert.match(html, /<symbol id="i-sources" viewBox="0 0 24 24">/);
  assert.match(html, /<dialog class="sheet prints-sheet" id="prints-sheet" aria-labelledby="prints-heading">/);
  assert.ok(!html.includes('id="title-prints"'));
  assert.match(html, /id="title-sources"/);
  assert.ok(html.indexOf('id="prints-sheet"') > html.indexOf('id="title-sheet"'));
  assert.ok(!/\.prints-summary/.test(css));
  assert.match(css, /\.prints-sheet \.sheet-body \{[^}]*padding-bottom: env\(safe-area-inset-bottom\)/);
});

/* Lights Out */

const lightsFetch = (calls, { prefs = { lights_out_mins: 23 * 60, rev: 1, is_default: true } } = {}) => (url, init = {}) => {
  const entry = { url: String(url), method: init.method || "GET", body: init.body ? JSON.parse(init.body) : null };
  calls.push(entry);
  if (entry.url === "/api/v1/household/prefs") {
    if (entry.method === "POST") {
      const next = entry.body.lights_out_mins === undefined ? prefs : { ...prefs, lights_out_mins: entry.body.lights_out_mins, rev: prefs.rev + 1, is_default: false };
      return w3aJsonReply(next);
    }
    return w3aJsonReply(prefs);
  }
  return w3aJsonReply({ items: [], has_more: false });
};

const TONIGHT_CATS = [
  { id: "trending_movies", label: "Trending", section: "movies", group: "trending" },
  { id: "tonight:ends_before:movies", label: "Ends Before 11 PM", section: "movies", group: "list" },
  { id: "tonight:under95:movies", label: "Under 95 Minutes", section: "movies", group: "list" },
];

test("Lights Out windows: 5 PM to 4 AM, Midnight is 0, Off is null", () => {
  const { api } = loadRemoteHelpers();
  for (const ok of [17 * 60, 21 * 60, 23 * 60 + 55, 0, 5, 4 * 60]) assert.equal(api.lightsOutMinsFrom(ok), ok);
  assert.equal(api.lightsOutMinsFrom(1440), 0, "24:00 normalizes to Midnight");
  assert.equal(api.lightsOutMinsFrom(null), null);
  for (const bad of [16 * 60 + 55, 4 * 60 + 5, 12 * 60, -5, 1500, 22.5, "2300", undefined]) assert.equal(api.lightsOutMinsFrom(bad), undefined, String(bad));
  assert.equal(api.minsFromTimeInput("22:57"), 22 * 60 + 55, "rounds to the nearest five minutes");
  assert.equal(api.minsFromTimeInput("23:58"), 0, "and wraps past midnight");
  assert.equal(api.minsFromTimeInput(""), null);
  assert.equal(api.minsFromTimeInput("25:00"), null);
});

test("a custom Lights Out time gets its own selected chip beside the presets, Off, and Custom…", () => {
  const { api } = loadRemoteHelpers();
  const tonight = plain(api.shelfGroupsFor("movies", TONIGHT_CATS, { lightsOut: 1 * 60 + 15 }))[0];
  assert.deepEqual(tonight.chips.map((c) => c.label), ["9:00 PM", "10:00 PM", "10:30 PM", "11:00 PM", "11:30 PM", "Midnight", "1:15 AM", "Off", "Custom…"]);
  assert.equal(tonight.defaultChip, "lights:75");
  // Early evening sorts before the late presets.
  const early = plain(api.shelfGroupsFor("movies", TONIGHT_CATS, { lightsOut: 18 * 60 }))[0];
  assert.equal(early.chips[0].label, "6:00 PM");
  // A preset adds nothing extra.
  assert.equal(plain(api.shelfGroupsFor("movies", TONIGHT_CATS, { lightsOut: 23 * 60 }))[0].chips.length, 8);
});

test("Lights Out sheet: a time outside 5 PM–4 AM stays open with the calm error; a valid one saves and syncs", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: lightsFetch(calls) });
  const { api } = remote;
  const sheet = remote.elementById("lights-out-sheet");
  const time = remote.elementById("lights-out-time");
  const error = remote.elementById("lights-out-error");
  api.openLightsOutSheet();
  assert.equal(sheet.open, true);
  assert.equal(time.value, "23:00");
  time.value = "14:30";
  remote.elementById("lights-out-form").dispatch("submit", { preventDefault() {} });
  assert.equal(error.textContent, "Pick a time between 5 PM and 4 AM");
  assert.equal(error.hidden, false);
  assert.equal(time.getAttribute("aria-invalid"), "true");
  assert.equal(sheet.open, true);
  assert.equal(calls.length, 0, "nothing is sent for an invalid time");
  // iOS ignores step: the change handler rounds to five minutes and clears the error.
  time.value = "22:47";
  time.dispatch("change");
  assert.equal(time.value, "22:45");
  assert.equal(error.hidden, true);
  remote.elementById("lights-out-form").dispatch("submit", { preventDefault() {} });
  assert.equal(sheet.open, false);
  assert.equal(api.savedLightsOut(), 22 * 60 + 45);
  assert.equal(remote.storage.get("velvet.lightsOut"), String(22 * 60 + 45));
  await w3aSettle();
  assert.deepEqual(calls.filter((c) => c.method === "POST").map((c) => c.body), [{ lights_out_mins: 22 * 60 + 45 }]);
});

test("choosing a chip posts the household pref; Off posts null and hides Ends Before but keeps Under 95", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: lightsFetch(calls) });
  const { api } = remote;
  api.renderShelfGroups(api.shelfGroupsFor("movies", TONIGHT_CATS));
  // The shelf-groups are rendered; build the Tonight chips as selectGroup would.
  const groups = plain(api.shelfGroupsFor("movies", TONIGHT_CATS));
  assert.ok(groups[0].chips.some((c) => c.id === "lights:off"));
  api.openShelf("lights:off");
  await w3aSettle();
  // Off loads no Ends Before feed at all.
  assert.ok(!calls.some((c) => c.url.startsWith("/api/v1/feed/tonight:fits")), calls.map((c) => c.url).join("\n"));
  assert.equal(remote.elementById("browse-status").textContent, "Ends Before is off · Pick a time to bring it back, or try Under 95 Minutes.");
  assert.equal(remote.elementById("browse-alt").hidden, false, "Under 95 stays on offer");
  assert.equal(remote.elementById("browse-grid").children.length, 0);
  // Merely showing a chip never writes the household pref.
  assert.ok(!calls.some((c) => c.method === "POST"));
  // A real brain answer for Off.
  api.applyHousehold({ lightsOut: null, rev: 5 });
  assert.equal(api.savedLightsOut(), null);
  assert.equal(remote.storage.get("velvet.lightsOut"), "off");
  assert.equal(plain(api.shelfGroupsFor("movies", TONIGHT_CATS, { lightsOut: api.savedLightsOut() }))[0].defaultChip, "lights:off");
  assert.equal(api.tonightFeedFor(null, 20 * 60), null);
});

test("household_prefs events update Lights Out; an older rev is ignored", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ fetchImpl: lightsFetch(calls) });
  const { api } = remote;
  await api.connect();
  remote.socket.receive({ type: "household_prefs", lights_out_mins: 22 * 60 + 30, rev: 7 });
  assert.equal(api.savedLightsOut(), 22 * 60 + 30);
  assert.equal(api.householdView().rev, 7);
  assert.equal(remote.storage.get("velvet.lightsOut"), String(22 * 60 + 30));
  remote.socket.receive({ type: "household_prefs", lights_out_mins: 21 * 60, rev: 6 });
  assert.equal(api.savedLightsOut(), 22 * 60 + 30, "a lower rev never undoes a newer choice");
  assert.equal(api.householdView().rev, 7);
  remote.socket.receive({ type: "household_prefs", lights_out_mins: null, rev: 8 });
  assert.equal(api.savedLightsOut(), null);
  remote.socket.receive({ type: "household_prefs", lights_out_mins: 12 * 60, rev: 9 });
  assert.equal(api.savedLightsOut(), null, "a value outside the window is dropped");
  remote.socket.receive({ type: "household_prefs", lights_out_mins: 1440, rev: 10 });
  assert.equal(api.savedLightsOut(), 0, "24:00 reads as Midnight");
});

test("on connect the phone adopts the household's Lights Out", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ fetchImpl: lightsFetch(calls, { prefs: { lights_out_mins: 22 * 60, rev: 4, is_default: false } }), preset: { "velvet.lightsOut": "1410" } });
  const { api } = remote;
  assert.equal(api.savedLightsOut(), 1410, "the offline cache serves until the brain answers");
  await api.loadHousehold();
  assert.equal(api.savedLightsOut(), 22 * 60);
  assert.equal(api.householdView().rev, 4);
  assert.ok(!calls.some((c) => c.method === "POST"), "a non-default household is never overwritten");
  assert.equal(remote.storage.get("velvet.lightsOut"), String(22 * 60));
});

test("a phone's older non-default choice migrates to a default household once, only_if_default", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({ fetchImpl: lightsFetch(calls), preset: { "velvet.lightsOut": "1440" } });
  const { api } = remote;
  assert.equal(api.savedLightsOut(), 0, "an old 24:00 value reads as Midnight");
  await api.loadHousehold();
  const posts = calls.filter((c) => c.method === "POST");
  assert.deepEqual(posts.map((c) => c.body), [{ lights_out_mins: 0, only_if_default: true }]);
  assert.equal(api.savedLightsOut(), 0);
  await api.loadHousehold();
  assert.equal(calls.filter((c) => c.method === "POST").length, 1, "migrates once, not on every connect");
  // A phone that never chose anything has nothing to migrate.
  const quiet = [];
  const fresh = loadRemoteHelpers({ fetchImpl: lightsFetch(quiet) });
  await fresh.api.loadHousehold();
  assert.ok(!quiet.some((c) => c.method === "POST"));
  assert.equal(fresh.api.savedLightsOut(), 23 * 60);
});

test("an early household_prefs WS snapshot never erases an offline pending choice or unmigrated legacy choice", async () => {
  // 1. Offline pending choice survives an early WS snapshot before loadHousehold replays it.
  const calls = [];
  let offline = true;
  const remote = loadRemoteHelpers({
    fetchImpl: async (url, init = {}) => {
      if (offline) throw new Error("offline");
      return lightsFetch(calls, { prefs: { lights_out_mins: 23 * 60, rev: 3, is_default: false } })(url, init);
    },
    preset: { "velvet.lightsOut.synced": "1" },
  });
  await remote.api.commitLightsOut(0); // Midnight while offline
  assert.equal(remote.api.savedLightsOut(), 0);
  await remote.api.connect();
  offline = false;
  remote.socket.receive({ type: "household_prefs", lights_out_mins: 23 * 60, rev: 3 });
  assert.equal(remote.api.savedLightsOut(), 0, "early WS snapshot must not overwrite pending offline edit");
  await remote.api.loadHousehold();
  assert.deepEqual(calls.filter((c) => c.method === "POST").map((c) => c.body), [{ lights_out_mins: 0 }]);
  assert.equal(remote.api.savedLightsOut(), 0);

  // 2. Unmigrated legacy choice survives an early rev=0 WS snapshot before migration runs.
  const migCalls = [];
  let releaseGet = null;
  const baseFetch = lightsFetch(migCalls);
  const legacy = loadRemoteHelpers({
    fetchImpl: async (url, init = {}) => {
      if (String(url).endsWith("/api/v1/household/prefs") && (!init.method || init.method === "GET")) {
        await new Promise((resolve) => { releaseGet = resolve; });
      }
      return baseFetch(url, init);
    },
    preset: { "velvet.lightsOut": "1200" },
  });
  await legacy.api.connect();
  const load = legacy.api.loadHousehold();
  legacy.socket.receive({ type: "household_prefs", lights_out_mins: 23 * 60, rev: 0 });
  assert.equal(legacy.api.savedLightsOut(), 1200, "rev=0 snapshot must not erase legacy choice before migration");
  releaseGet?.();
  await load;
  assert.deepEqual(migCalls.filter((c) => c.method === "POST").map((c) => c.body), [{ lights_out_mins: 1200, only_if_default: true }]);
  assert.equal(legacy.api.savedLightsOut(), 1200);
});

/* ---------- Phone Remote: Watch Here full screen on phones, resume on the phone, episode scores ---------- */

/** Watch here, with the stage and video primed before the catch so the first render sees them. */
async function caughtWith(prime, options = {}) {
  const harness = watchRemote(catchRoutes(), options);
  const { remote, video } = harness;
  prime(harness);
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  await settle();
  return harness;
}

function fakeOrientation() {
  const orientation = {
    locks: [],
    unlocks: 0,
    lock(kind) { orientation.locks.push(kind); return Promise.resolve(); },
    unlock() { orientation.unlocks += 1; },
  };
  return orientation;
}

test("Watch here goes full screen on an Android phone: clears a manual turn, locks landscape, and unlocks on the way out", async () => {
  const orientation = fakeOrientation();
  let requests = 0;
  let exits = 0;
  const harness = await caughtWith(({ remote }) => {
    remote.elementById("watch-stage").requestFullscreen = async () => { requests += 1; };
    remote.sandbox.document.exitFullscreen = async () => { exits += 1; };
  }, { navigator: PIXEL, globals: { screen: { orientation } } });
  const { remote } = harness;
  const button = remote.elementById("watch-fullscreen");
  assert.equal(button.hidden, false, "a phone with the Fullscreen API gets the button");
  assert.equal(button.getAttribute("aria-label"), "Full screen");

  // Turned on its side by hand first: native full screen must not turn it a second time.
  remote.elementById("watch-rotate").dispatch("click");
  assert.equal(remote.elementById("watch").dataset.rotate, "90");
  button.dispatch("click");
  assert.equal(requests, 1);
  assert.equal(remote.elementById("watch").dataset.rotate, "0", "the manual turn is cleared on the way in");
  await settle();
  assert.deepEqual(orientation.locks, ["landscape"]);

  remote.sandbox.document.fullscreenElement = remote.elementById("watch-stage");
  remote.documentDispatch("fullscreenchange");
  assert.equal(button.getAttribute("aria-label"), "Exit full screen");
  assert.equal(remote.elementById("watch-fullscreen-icon").getAttribute("href"), "#i-shrink");

  button.dispatch("click");
  assert.equal(exits, 1);
  assert.equal(requests, 1, "a second tap leaves, never re-enters");
  assert.ok(orientation.unlocks >= 1);
  remote.sandbox.document.fullscreenElement = null;
  const before = orientation.unlocks;
  remote.documentDispatch("fullscreenchange");
  assert.equal(orientation.unlocks, before + 1, "leaving by the system gesture frees the lock too");
  assert.equal(button.getAttribute("aria-label"), "Full screen");

  // A browser that refuses (or a lock that throws) leaves the screen as it is, quietly.
  remote.elementById("watch-stage").requestFullscreen = () => Promise.reject(new Error("denied"));
  orientation.locks.length = 0;
  button.dispatch("click");
  await settle();
  assert.deepEqual(orientation.locks, [], "no lock when full screen was refused");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Watch here on an iPhone uses Safari's native video full screen and follows its begin and end events", async () => {
  let entered = 0;
  let exited = 0;
  const harness = await caughtWith(({ video }) => {
    video.webkitEnterFullscreen = () => { entered += 1; };
    video.webkitExitFullscreen = () => { exited += 1; };
  }, { navigator: IPHONE });
  const { remote, video } = harness;
  const button = remote.elementById("watch-fullscreen");
  assert.equal(button.hidden, false, "iOS Safari's video full screen counts");
  assert.equal(remote.api.fullscreenSupported(), true);
  button.dispatch("click");
  assert.equal(entered, 1);
  video.webkitDisplayingFullscreen = true;
  video.dispatch("webkitbeginfullscreen");
  assert.equal(button.getAttribute("aria-label"), "Exit full screen");
  button.dispatch("click");
  assert.equal(exited, 1);
  assert.equal(entered, 1);
  video.webkitDisplayingFullscreen = false;
  video.dispatch("webkitendfullscreen");
  assert.equal(button.getAttribute("aria-label"), "Full screen");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("playFields sends start_secs only for an explicit, finite, non-negative start", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(plain(api.playFields({ mediaId: "movie:1", startSecs: 862.12345 })).start_secs, 862.123);
  assert.equal(plain(api.playFields({ mediaId: "movie:1", startSecs: 0 })).start_secs, 0);
  for (const startSecs of [undefined, null, -1, Number.NaN, Infinity, "12"]) {
    assert.ok(!("start_secs" in plain(api.playFields({ mediaId: "movie:1", startSecs }))), String(startSecs));
  }
  assert.deepEqual(plain(api.playFields({ mediaId: "movie:1", streamId: "c1", startSecs: 30 })), { media_id: "movie:1", season: null, episode: null, stream_id: "c1", start_secs: 30 });
});

test("isResumableProgress: a real playhead or a mid-film percent, never a finished or barely started title", () => {
  const { api } = loadRemoteHelpers();
  const yes = [
    { progressSecs: 862 },
    { progressSecs: 15 },
    { progressSecs: null, progressPct: 42 },
  ];
  const no = [
    {},
    { progressSecs: 14, progressPct: 1 },
    { progressSecs: null, progressPct: 98.5 },
    { progressSecs: 3000, watched: true },
    { progressSecs: null, progressPct: 0.5 },
  ];
  for (const p of yes) assert.equal(api.isResumableProgress(p), true, JSON.stringify(p));
  for (const p of no) assert.equal(api.isResumableProgress(p), false, JSON.stringify(p));
});

const MATRIX = { id: "movie:603", kind: "movie", title: "The Matrix", year: 1999, runtime_mins: 136 };

/** A Title Detail brain: `/media/{id}` and `/series/{id}` from `items`, prints from printsCandidates. */
function resumeFetch(items, calls = []) {
  return (url, init = {}) => {
    const path = String(url).replace(/^https?:\/\/[^/]+/, "");
    calls.push(path);
    if (path === "/api/v1/streams/resolve") return w3aJsonReply({ candidates: printsCandidates, auto_play: { id: "c1" } });
    if (Object.hasOwn(items, path)) return w3aJsonReply(items[path]);
    return w3aJsonReply({});
  };
}

async function titleRemote(items) {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: resumeFetch(items) });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [TV] });
  await w3aSettle(10);
  return remote;
}

const plays = (remote) => remote.socket.sent.filter((e) => e.type === "play_media");

test("an in-progress movie asks Resume or Start from beginning on the phone, and sends the explicit start", async () => {
  const progress = { position_secs: 862, duration_secs: 8160, percent: 10.5, watched: false };
  const remote = await titleRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress } });
  const { api } = remote;
  const sheet = remote.elementById("resume-sheet");

  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-play").dispatch("click");
  assert.equal(sheet.open, true, "the phone asks, not the TV");
  assert.equal(plays(remote).length, 0, "nothing is sent until the viewer chooses");
  assert.equal(remote.elementById("resume-heading").textContent, "The Matrix");
  assert.equal(remote.elementById("resume-context").textContent, "1999");
  assert.equal(remote.elementById("resume-detail").textContent, "Stopped at 14:22");
  assert.equal(remote.elementById("resume-continue-label").textContent, "Resume from 14:22");
  assert.equal(remote.elementById("resume-restart-label").textContent, "Start from beginning");

  remote.elementById("resume-continue").dispatch("click");
  assert.equal(sheet.open, false);
  assert.deepEqual(plays(remote).at(-1), { type: "play_media", viewer_id: "household", target_device_id: "tv-1", media_id: "movie:603", season: null, episode: null, stream_id: null, start_secs: 862 });
  await w3aSettle(750);
  assert.equal(remote.elementById("title-sheet").open, false, "back to the remote after choosing");

  // Start from beginning sends an explicit zero, so the TV never asks either.
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-play").dispatch("click");
  assert.equal(sheet.open, true);
  remote.elementById("resume-restart").dispatch("click");
  assert.equal(sheet.open, false);
  assert.equal(plays(remote).at(-1).start_secs, 0);
  assert.equal(plays(remote).length, 2);
});

test("Choose Source on an in-progress movie asks on the phone and keeps the chosen print", async () => {
  const progress = { position_secs: 862, duration_secs: 8160, percent: 10.5, watched: false };
  const remote = await titleRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress } });
  const { api } = remote;
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-sources").dispatch("click");
  await w3aSettle(40);
  const list = remote.elementById("print-list");
  assert.equal(list.children.length, 2);
  const printRow = list.children[1];
  printRow.children[0].dispatch("click");
  const sheet = remote.elementById("resume-sheet");
  assert.equal(sheet.open, true);
  assert.equal(plays(remote).length, 0);
  assert.equal(remote.elementById("resume-context").textContent, "1999 · Chosen source");
  remote.elementById("resume-continue").dispatch("click");
  const sent = plays(remote).at(-1);
  assert.equal(sent.stream_id, "c2", "the picked print survives the question");
  assert.equal(sent.start_secs, 862);
  assert.equal(printRow.dataset.sent, "true");
  await w3aSettle(750);
  assert.equal(remote.elementById("prints-sheet").open, false);
  assert.equal(remote.elementById("title-sheet").open, false);

  // Start from beginning on a chosen print, too.
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-sources").dispatch("click");
  await w3aSettle(40);
  remote.elementById("print-list").children[0].children[0].dispatch("click");
  remote.elementById("resume-restart").dispatch("click");
  assert.equal(plays(remote).at(-1).stream_id, "c1");
  assert.equal(plays(remote).at(-1).start_secs, 0);
});

test("unwatched and watched titles still play in one tap, with no question and no start_secs", async () => {
  for (const progress of [null, { position_secs: 8100, duration_secs: 8160, percent: 99, watched: true }]) {
    const remote = await titleRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress } });
    const { api } = remote;
    api.openTitle(api.titleFromItem(MATRIX));
    await w3aSettle(20);
    remote.elementById("title-play").dispatch("click");
    assert.equal(remote.elementById("resume-sheet").open, false);
    assert.equal(plays(remote).length, 1);
    assert.ok(!("start_secs" in plays(remote)[0]));
    // Choose Source is one tap as well.
    api.openTitle(api.titleFromItem(MATRIX));
    await w3aSettle(20);
    remote.elementById("title-sources").dispatch("click");
    await w3aSettle(40);
    remote.elementById("print-list").children[0].children[0].dispatch("click");
    assert.equal(remote.elementById("resume-sheet").open, false);
    assert.equal(plays(remote).length, 2);
    assert.equal(plays(remote)[1].stream_id, "c1");
    assert.ok(!("start_secs" in plays(remote)[1]));
  }
});

const GOT = { id: "series:1399", kind: "series", title: "Game of Thrones", year: 2011 };
const GOT_DETAIL = {
  item: GOT,
  seasons: [{ season_number: 1, episode_count: 3 }],
  active_season: 1,
  next_up: { season: 1, episode: 2, title: "The Kingsroad", resume_secs: 960, is_resume: true },
  episodes: [
    { season: 1, episode: 1, title: "Winter Is Coming", overview: "", runtime_mins: 62, rating: 8.6, progress: { position_secs: 3700, duration_secs: 3720, percent: 99.5, watched: true } },
    { season: 1, episode: 2, title: "The Kingsroad", overview: "", runtime_mins: 56, rating: 8.24, progress: { position_secs: 960, duration_secs: 3360, percent: 28.6, watched: false } },
    { season: 1, episode: 3, title: "Lord Snow", overview: "", runtime_mins: 58, rating: 0 },
  ],
};

const EVERYONE = { id: "household", name: "Everyone", color: "oxblood", avatar: "initials", source_matching: "balanced", audio_mode: "original" };
const ALEX = { ...EVERYONE, id: "profile:1", name: "Alex", avatar: "leaf", color: "bottle" };
const GUEST = { ...EVERYONE, id: "guest", name: "Guest night" };
const ALEX_AUDIENCE = { kind: "viewer", name: "Alex", profile_id: ALEX.id };

function profileFixture(extra = {}, options = {}) {
  const list = { profiles: [EVERYONE, ALEX, GUEST], active_id: "household", default_id: "household" };
  const harness = watchRemote({
    "GET /api/v1/profiles": () => [200, structuredClone(list)],
    "POST /api/v1/profiles": (body) => {
      const updated = { ...list.profiles.find((p) => p.id === body.id), ...body, id: body.id || "profile:new" };
      list.profiles = [...list.profiles.filter((p) => p.id !== updated.id), updated];
      return [200, updated];
    },
    "POST /api/v1/profiles/select": ({ profile_id }) => {
      list.active_id = profile_id;
      return [200, structuredClone(list)];
    },
    "POST /api/v1/profiles/default": ({ profile_id }) => {
      list.default_id = profile_id;
      return [200, structuredClone(list)];
    },
    "POST /api/v1/profiles/delete": ({ profile_id, confirm }) => {
      if (!confirm) return [400, { error: "confirm required" }];
      list.profiles = list.profiles.filter((p) => p.id !== profile_id);
      if (profile_id === list.default_id) list.default_id = "household";
      if (profile_id === list.active_id) list.active_id = "household";
      return [200, structuredClone(list)];
    },
    "GET /api/v1/media/movie%3A603": () => [200, MATRIX],
    "GET /api/v1/series/1399": () => [200, GOT_DETAIL],
    "GET /api/v1/radar": () => [200, { items: [] }],
    ...extra,
  }, { dom: true, ...options });
  const { remote } = harness;
  const setRoom = (audience, playing = null) => {
    list.active_id = remote.api.viewerIdFor(audience);
    remote.socket.receive({ type: "device_list", devices: [{ ...TV, audience, now_playing: playing }] });
  };
  const connect = async (audience = null, playing) => {
    await remote.api.connect();
    setRoom(audience, playing);
    await settle();
  };
  return { ...harness, roster: list, setRoom, connect, node: remote.elementById };
}

/** A Brain and one browser for viewers chosen with no TV online. `reload` keeps its storage. */
function soloFixture({ kept = null, tab = null, extra = {} } = {}) {
  const KIDS = { ...EVERYONE, id: "profile:kids", name: "Kids", is_kids: true, max_maturity: "pg" };
  const DAD = { ...EVERYONE, id: "profile:dad", name: "Dad", pin_required: true, pin_length: 4 };
  const brain = { profiles: [EVERYONE, ALEX, KIDS, DAD, GUEST], guardian: false, token: "t".repeat(64) };
  const local = new Map(kept ? [["velvet.solo_viewer", JSON.stringify(kept)]] : []);
  const session = new Map(tab ? [["velvet.solo_viewer", JSON.stringify(tab)]] : []);
  const store = (map) => ({
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  });
  const tv = { ...TV, online: false, audience: null };
  const admitted = (id, headers) => brain.profiles.some((p) => p.id === id)
    && (id !== DAD.id || headers["X-Velvet-Viewer-Token"] === brain.token);
  const roster = (active, token) => ({
    profiles: brain.profiles, active_id: active, default_id: "household",
    active_restricted: active === KIDS.id,
    parental_pin_configured: brain.guardian, ...(brain.guardian ? { parental_pin_length: 4 } : {}),
    ...(token ? { viewer_token: token } : {}),
  });
  const routes = {
    "GET /api/v1/profiles": (_body, calls, init) => {
      const query = new URLSearchParams(calls.at(-1).path.split("?")[1]);
      if (query.get("device_id")) return [200, { ...roster(tv.audience?.profile_id || "household"), room_rev: 1 }];
      const id = query.get("viewer_id") || "household";
      return [200, roster(admitted(id, init.headers) ? id : "household")];
    },
    "POST /api/v1/profiles/select": (body) => {
      const needs = body.profile_id === DAD.id ? [DAD.id, "4829"]
        : brain.guardian && body.expected_profile_id === KIDS.id ? ["household", "8472"] : null;
      if (needs && body.pin !== needs[1]) {
        return [403, { code: body.pin ? "PIN_INVALID" : "PIN_REQUIRED", error: "PIN", pin_target: needs[0], pin_length: 4, attempts_left: 4 }];
      }
      if (body.device_id) tv.audience = { kind: "viewer", name: "Alex", profile_id: body.profile_id };
      return [200, roster(body.profile_id, body.profile_id === DAD.id ? brain.token : null)];
    },
    "GET /api/v1/home": (_body, _calls, init) => {
      const id = init.headers["X-Velvet-Profile"];
      if (init.headers["X-Velvet-Device"] || admitted(id, init.headers)) return [200, { rails: [] }];
      return id === DAD.id ? [403, { code: "VIEWER_TOKEN_REQUIRED", error: "PIN", pin_target: id, pin_length: 4 }]
        : [409, { error: "profile_changed" }];
    },
    "GET /api/v1/radar": () => [200, { items: [] }],
    ...extra,
  };
  const open = () => {
    const harness = watchRemote(routes, {
      dom: true, globals: { localStorage: store(local), sessionStorage: store(session) },
    });
    const { remote } = harness;
    const node = remote.elementById;
    return {
      ...harness,
      node,
      connect: async (devices = []) => {
        await remote.api.connect();
        remote.socket.receive({ type: "device_list", devices });
        await settle();
      },
      devices: (devices) => remote.socket.receive({ type: "device_list", devices }),
      reconnect: async (devices = []) => {
        remote.socket.listeners.get("close")();
        await remote.api.connect();
        remote.socket.listeners.get("open")();
        remote.socket.receive({ type: "device_list", devices });
        await settle();
      },
      choose: async (name) => {
        if (!node("audience-sheet").open) node("room-bar").dispatch("click");
        await settle();
        const at = brain.profiles.findIndex((p) => p.name === name);
        const button = node("audience-list").children[at].children[0];
        assert.equal(button.disabled, false);
        button.dispatch("click");
        await settle();
      },
      enterPin: async (pin) => {
        assert.equal(node("pin-sheet").open, true);
        node("pin-input").value = pin;
        node("pin-form").dispatch("submit", { preventDefault() {} });
        await settle();
      },
      viewers: (suffix) => harness.sent(suffix).map((c) => [c.headers["X-Velvet-Device"], c.headers["X-Velvet-Profile"]]),
    };
  };
  return { KIDS, DAD, brain, tv, local, session, open };
}

test("With no TV online a browser switches its own viewer, and a reload starts as that viewer", async () => {
  for (const tvs of ["none", "asleep"]) {
    const { KIDS, tv, local, session, open } = soloFixture();
    const devices = tvs === "none" ? [] : [tv];
    const page = open();
    await page.connect(devices);
    page.remote.api.setMode("browse");
    await settle();
    page.node("room-bar").dispatch("click");
    await settle();
    assert.match(page.node("audience-note").textContent, tvs === "none"
      ? /^No TV is connected\. Switching changes Browse, Search and Watch Here on this phone only\.$/
      : new RegExp(`^${TV.name} is offline\\. Switching changes`));
    await page.choose("Kids");
    const [select] = page.sent("/profiles/select");
    assert.deepEqual(select.body, { profile_id: KIDS.id, expected_profile_id: "household" }, "no TV is named");
    assert.equal(page.node("audience-sheet").open, false);
    assert.equal(page.node("room-bar-audience").textContent, "Kids");
    assert.equal(page.node("room-bar-room").textContent, "This phone");
    assert.deepEqual(page.viewers("/home").at(-1), [undefined, KIDS.id]);
    assert.equal(JSON.parse(local.get("velvet.solo_viewer")).id, KIDS.id);
    assert.equal(session.size, 0);

    // No TV default to set, and no TV default to point at.
    page.node("room-bar").dispatch("click");
    await settle();
    page.node("audience-list").children[1].children[1].dispatch("click");
    assert.equal(page.node("profile-default").hidden, true);

    // Nothing is ever asked for as Everyone, not even before the TV list arrives.
    const again = open();
    again.remote.api.setMode("browse");
    await settle();
    await again.connect(devices);
    const asked = again.calls.filter((c) => c.headers["X-Velvet-Profile"]);
    assert.ok(again.sent("/home").length > 0);
    assert.deepEqual([...new Set(asked.map((c) => c.headers["X-Velvet-Profile"]))], [KIDS.id]);
    assert.ok(asked.every((c) => !c.headers["X-Velvet-Device"]));
    assert.equal(again.sent("/profiles").at(-1).path, "/api/v1/profiles?viewer_id=profile%3Akids");
    assert.equal(again.node("room-bar-audience").textContent, "Kids");
  }
});

test("A browser's own viewer yields to an online TV and returns untouched when the TV sleeps", async () => {
  const { KIDS, tv, local, open } = soloFixture();
  const page = open();
  await page.connect([tv]);
  page.remote.api.setMode("browse");
  await page.choose("Kids");

  page.devices([{ ...tv, online: true, room_rev: 2, audience: null }]);
  await settle();
  assert.deepEqual(page.viewers("/home").at(-1), [TV.device_id, "household"]);
  assert.equal(page.node("room-bar-room").textContent, TV.name);
  await page.choose("Alex");
  assert.equal(page.sent("/profiles/select").at(-1).body.device_id, TV.device_id);
  assert.equal(JSON.parse(local.get("velvet.solo_viewer")).id, KIDS.id, "a TV switch is not this browser's");

  page.devices([{ ...tv, online: false, room_rev: 5, audience: null }]);
  await settle();
  assert.deepEqual(page.viewers("/home").at(-1), [undefined, KIDS.id]);
  // Choosing here must not rewrite what the sleeping TV is known to be on.
  await page.choose("Everyone");
  page.devices([{ ...tv, online: true, room_rev: 6, audience: ALEX_AUDIENCE }]);
  await settle();
  assert.equal(page.node("room-bar-audience").textContent, "Alex");
  assert.deepEqual(page.viewers("/home").at(-1), [TV.device_id, ALEX.id]);
});

test("An offline TV's default viewer still applies until the browser chooses its own", async () => {
  const { KIDS, brain, tv, open } = soloFixture();
  brain.guardian = true;
  const page = open();
  page.remote.api.setMode("browse");
  tv.audience = { kind: "viewer", name: "Kids", profile_id: KIDS.id };
  await page.connect([{ ...tv, room_rev: 1 }]);
  assert.deepEqual(page.viewers("/home").at(-1), [TV.device_id, KIDS.id]);
  await page.choose("Alex");
  assert.equal(page.sent("/profiles/select").length, 0, "leaving Kids asks for the Guardian PIN first");
  await page.enterPin("8472");
  assert.deepEqual(page.sent("/profiles/select")[0].body, {
    profile_id: ALEX.id, expected_profile_id: KIDS.id, pin: "8472",
  });
  assert.deepEqual(page.viewers("/home").at(-1), [undefined, ALEX.id]);
  assert.equal(page.node("room-bar-audience").textContent, "Alex");
  assert.equal(page.node("pref-profiles-row").hidden, false, "the roster that confirmed the switch is kept");
});

test("Losing a PIN profile beside a sleeping TV returns to that TV's default, not to the lost profile", async () => {
  const { brain, tv, open } = soloFixture();
  const page = open();
  await page.connect([tv]);
  page.remote.api.setMode("browse");
  await page.choose("Dad");
  await page.enterPin("4829");
  assert.equal(page.node("room-bar-audience").textContent, "Dad");
  brain.token = "u".repeat(64);
  page.remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(page.node("room-bar-audience").textContent, "Everyone");
  assert.deepEqual(page.viewers("/home").at(-1), [TV.device_id, "household"]);
  assert.ok(page.viewers("/home").every(([device, viewer]) => !device || viewer === "household"),
    "the sleeping TV was never taken to be on Dad");
});

test("Guest night and a PIN profile last as long as the tab, with the PIN's proof on every request", async () => {
  const { KIDS, DAD, brain, local, session, open } = soloFixture({ kept: { id: "profile:kids", name: "Kids" } });
  const page = open();
  await page.connect();
  page.remote.api.setMode("browse");
  await page.choose("Dad");
  await page.enterPin("0000");
  assert.equal(page.node("pin-error").textContent, "That PIN didn’t match. 4 tries left.");
  await page.enterPin("4829");
  assert.equal(page.node("pin-sheet").open, false);
  assert.equal(page.node("room-bar-audience").textContent, "Dad");
  assert.equal(page.sent("/home").at(-1).headers["X-Velvet-Viewer-Token"], brain.token);
  assert.equal(JSON.parse(session.get("velvet.solo_viewer")).id, DAD.id);
  assert.ok(![...local.values()].join().includes(brain.token), "the proof never reaches localStorage");

  // The same tab reloads as Dad.
  const reloaded = open();
  await reloaded.connect();
  reloaded.remote.api.setMode("browse");
  await settle();
  assert.equal(reloaded.node("room-bar-audience").textContent, "Dad");
  assert.equal(reloaded.sent("/home").at(-1).headers["X-Velvet-Viewer-Token"], brain.token);

  // The Brain restarted or Dad changed the PIN: back to Kids underneath, not to Everyone.
  brain.token = "u".repeat(64);
  reloaded.remote.api.setMode("remote");
  reloaded.remote.api.openTitle(reloaded.remote.api.titleFromItem(MATRIX));
  reloaded.remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(reloaded.node("room-bar-audience").textContent, "Kids");
  assert.equal(reloaded.node("toast-text").textContent, "Dad needs its PIN again");
  assert.equal(session.size, 0);
  assert.equal(reloaded.node("title-sheet").open, false, "Dad's open title is gone");

  await reloaded.choose("Guest night");
  assert.equal(JSON.parse(session.get("velvet.solo_viewer")).id, "guest");
  assert.equal(JSON.parse(local.get("velvet.solo_viewer")).id, KIDS.id);
  session.clear(); // the tab was closed
  const next = open();
  await next.connect();
  assert.equal(next.node("room-bar-audience").textContent, "Kids");
});

test("A locked or deleted viewer found on reload falls back instead of failing every request", async () => {
  const dad = { id: "profile:dad", name: "Dad", token: "expired" };
  for (const [stored, note] of [
    [{ tab: dad }, "Dad needs its PIN again"],
    [{ kept: { id: "profile:gone", name: "Robin" } }, "Robin is no longer available"],
  ]) {
    const { local, session, open } = soloFixture(stored);
    const page = open();
    page.remote.api.setMode("browse");
    await settle();
    await page.connect();
    assert.equal(page.node("room-bar-audience").textContent, "Everyone");
    assert.deepEqual(page.viewers("/home").at(-1), [undefined, "household"]);
    assert.equal(page.node("toast-text").textContent, note);
    assert.equal(local.size + session.size, [...local.keys()].filter((k) => k !== "velvet.solo_viewer").length);
  }
  // Nonsense in storage is ignored.
  const { open } = soloFixture({ kept: { id: "viewer:kim" } });
  const page = open();
  await page.connect();
  assert.equal(page.node("room-bar-audience").textContent, "Everyone");
});

test("Watch Here starts as the browser's own viewer and is stopped with consent before a switch", async () => {
  const session = { ...SESSION, from_device: null, from_name: null };
  const { KIDS, open } = soloFixture({
    kept: { id: "profile:kids", name: "Kids" },
    extra: {
      "POST /api/v1/watch": (body) => [200, { ...session, audience: body.audience }],
      "GET /api/v1/watch/s1": () => [200, session],
      "POST /api/v1/watch/s1/release": () => [200, { ok: true, lease: null }],
      "POST /api/v1/progress": () => [200, { ok: true, applied: true }],
    },
  });
  const page = open();
  await page.connect();
  await page.remote.api.watchHereTitle({ mediaId: "movie:603", kind: "movie", title: "The Matrix" });
  await settle();
  const [start] = page.sent("/watch");
  assert.equal(start.headers["X-Velvet-Profile"], KIDS.id);
  assert.equal(start.headers["X-Velvet-Device"], undefined);
  assert.equal(start.body.audience.profile_id, KIDS.id);
  assert.ok(page.remote.api.watchState.session);

  await page.choose("Alex");
  assert.equal(page.node("profile-confirm").open, true);
  assert.equal(page.node("profile-confirm-message").textContent,
    "Playback will stop on this phone. Progress stays with the current viewer.");
  assert.equal(page.sent("/profiles/select").length, 0);
  page.node("profile-proceed").dispatch("click");
  await settle(32);
  assert.equal(page.sent("/profiles/select").length, 1);
  assert.equal(page.remote.api.watchState.session, null);
  assert.equal(page.sent("/watch/s1/release").length, 1);
  assert.equal(page.node("room-bar-audience").textContent, "Alex");
});

test("A PIN entered for a TV that then sleeps does not switch the browser instead", async () => {
  const { tv, local, session, open } = soloFixture();
  const page = open();
  await page.connect([{ ...tv, online: true }]);
  await page.choose("Dad");
  page.devices([{ ...tv, room_rev: 2 }]);
  await settle();
  await page.enterPin("4829");
  assert.equal(page.node("pin-error").textContent, `${TV.name} is asleep.`);
  assert.equal(page.sent("/profiles/select").length, 0);
  assert.equal(local.has("velvet.solo_viewer") || session.has("velvet.solo_viewer"), false);
});

test("On a PIN profile, changing that PIN asks for it, and a lost viewer never blocks the settings PIN", async () => {
  const pins = [];
  const unlocks = [];
  let brain;
  const fixture = soloFixture({ extra: {
    "POST /api/v1/profiles/pin": (body, _calls, init) => {
      pins.push(init.headers);
      if (init.headers["X-Velvet-Viewer-Token"] !== brain.token) {
        return [403, { code: "VIEWER_TOKEN_REQUIRED", error: "PIN", pin_target: "profile:dad", pin_length: 4 }];
      }
      return init.headers["X-Velvet-Parental-Token"] === "d".repeat(64) ? [200, { ok: true }]
        : [403, { code: "PIN_REQUIRED", error: "PIN", pin_target: "profile:dad", pin_length: 4 }];
    },
    "POST /api/v1/profiles/unlock": (body, _calls, init) => {
      unlocks.push({ body, headers: init.headers });
      return [200, { token: "d".repeat(64), expires_in_secs: 900, scope_profile_id: body.profile_id }];
    },
  } });
  brain = fixture.brain;
  const { session, open } = fixture;
  // The unlock from a while ago has lapsed on the Brain, but this tab can't know that.
  session.set("velvet.parental_token", "e".repeat(64));
  const page = open();
  await page.connect();
  await page.choose("Dad");
  await page.enterPin("4829");
  const savePin = async () => {
    if (!page.node("audience-sheet").open) page.node("room-bar").dispatch("click");
    await settle();
    page.node("audience-list").children[3].children[1].dispatch("click");
    await settle();
    page.node("profile-pin-toggle").dispatch("click");
    page.node("profile-pin-new").value = "5937";
    page.node("profile-pin-confirm").value = "5937";
    page.node("profile-pin-save").dispatch("click");
    await settle();
  };
  await savePin();
  assert.equal(page.node("pin-heading").textContent, "Enter PIN for Dad");
  await page.enterPin("4829");
  assert.deepEqual(unlocks[0].body, { pin: "4829", profile_id: "profile:dad" });
  assert.equal(unlocks[0].headers["X-Velvet-Profile"], undefined, "unlocking names no viewer");
  assert.equal(unlocks[0].headers["X-Velvet-Viewer-Token"], undefined);
  assert.equal(pins.length, 2);
  assert.equal(page.node("toast-text").textContent, "Profile PIN saved");
  assert.equal(page.node("room-bar-audience").textContent, "Dad");

  // Now the Brain no longer accepts this tab as Dad: no PIN prompt can fix that request.
  page.node("profile-editor").close();
  brain.token = "u".repeat(64);
  await savePin();
  assert.equal(pins.length, 3);
  assert.equal(page.node("pin-sheet").open, false);
  assert.equal(page.node("room-bar-audience").textContent, "Everyone");
  assert.equal(page.node("toast-text").textContent, "Dad needs its PIN again");
});

test("A TV that wakes while the browser is switching keeps its own viewer and the phone keeps playing", async () => {
  let answer;
  const phone = { ...SESSION, from_device: null, from_name: null };
  const { KIDS, tv, brain, local, open } = soloFixture({ extra: {
    "POST /api/v1/watch": (body) => [200, { ...phone, audience: body.audience }],
    "GET /api/v1/watch/s1": () => [200, phone],
    "POST /api/v1/watch/s1/release": () => [200, { ok: true, lease: null }],
    "POST /api/v1/progress": () => [200, { ok: true, applied: true }],
    "POST /api/v1/profiles/select": () => new Promise((resolve) => { answer = resolve; }),
  } });
  // The sleeping TV lends its default, Kids, so waking up on it changes neither room nor viewer.
  tv.audience = { kind: "viewer", name: "Kids", profile_id: KIDS.id };
  const page = open();
  await page.connect([{ ...tv, room_rev: 1 }]);
  await page.remote.api.watchHereTitle({ mediaId: "movie:603", kind: "movie", title: "The Matrix" });
  await settle();
  assert.ok(page.remote.api.watchState.session);
  await page.choose("Alex");
  page.node("profile-proceed").dispatch("click");
  await settle();
  const reads = page.sent("/profiles").length;

  page.devices([{ ...tv, online: true, room_rev: 1 }]);
  await settle();
  answer([200, { profiles: brain.profiles, active_id: ALEX.id, default_id: "household", active_restricted: false }]);
  await settle(32);
  assert.equal(page.node("room-bar-audience").textContent, "Kids");
  assert.equal(local.has("velvet.solo_viewer"), false, "nobody chose a viewer for the TV's room");
  assert.ok(page.remote.api.watchState.session, "what is playing here was not stopped");
  assert.equal(page.sent("/watch/s1/release").length, 0);
  assert.equal(page.node("toast-text").textContent, `${TV.name} is selected now. Choose again.`);
  const roster = page.sent("/profiles").slice(reads);
  assert.deepEqual(roster.map((c) => c.path), [`/api/v1/profiles?device_id=${TV.device_id}`]);
  assert.equal(page.node("audience-list").children[2].children[0].getAttribute("aria-checked"), "true");
});

test("A TV that sleeps and wakes on the same viewer during a switch keeps the phone playing", async () => {
  // `seen` is the TV's rows before the answer, as [room_rev, online, audience].
  const slept = [[6, false, null], [8, true, null]];
  for (const [name, seen, answer, switched] of [
    ["an answer from before it slept", slept, { active_id: ALEX.id, room_rev: 5 }, false],
    ["an answer without a revision", slept, { active_id: ALEX.id }, false],
    ["an answer from after it woke", slept, { active_id: "household", room_rev: 8 }, false],
    ["a switch made after it woke", slept, { active_id: ALEX.id, room_rev: 9 }, true],
    ["no sleep, the TV just moved on as Alex", [[6, true, ALEX_AUDIENCE]], { active_id: ALEX.id, room_rev: 5 }, true],
  ]) {
    let select;
    const { remote, node, sent, roster } = profileFixture(catchRoutes({
      "POST /api/v1/watch": () => [200, SESSION],
      "POST /api/v1/profiles/select": () => new Promise((resolve) => { select = resolve; }),
    }));
    const row = (room_rev, online, audience) => remote.socket.receive({
      type: "device_list", devices: [{ ...TV, room_rev, online, audience, now_playing: null }],
    });
    await remote.api.connect();
    row(4, true, null);
    await settle();
    await remote.api.watchHereTitle({ mediaId: MATRIX.id, kind: "movie" });
    assert.ok(remote.api.watchState.session, name);
    node("room-bar").dispatch("click");
    await settle();
    node("audience-list").children[1].children[0].dispatch("click");
    node("profile-proceed").dispatch("click");
    await settle();
    const reads = sent("/profiles").length;

    roster.active_id = remote.api.viewerIdFor(seen.at(-1)[2]);
    for (const state of seen) row(...state);
    await settle();
    select([200, { ...structuredClone(roster), ...answer }]);
    await settle(32);
    assert.equal(sent("/release").length, switched ? 1 : 0, name);
    assert.equal(Boolean(remote.api.watchState.session), !switched, name);
    assert.equal(node("room-bar-audience").textContent, switched ? "Alex" : "Everyone", name);
    if (!switched) {
      assert.equal(sent("/profiles").length, reads + 1, `${name}: the roster is read again`);
      assert.equal(node("toast-text").textContent, `${TV.name} went back to another viewer. Choose again.`, name);
    }
  }
});

test("With no TV, profiles that failed to load can still be opened and tried again", async () => {
  let down = true;
  const good = { profiles: [EVERYONE, ALEX, GUEST], active_id: "household", default_id: "household" };
  const { open } = soloFixture({ extra: {
    "GET /api/v1/profiles": () => (down ? [503, { error: "profile storage unavailable" }] : [200, good]),
  } });
  const page = open();
  await page.connect();
  for (const id of ["room-bar", "pref-profiles-row"]) assert.equal(page.node(id).hidden, false, id);

  page.node("room-bar").dispatch("click");
  assert.equal(page.node("audience-sheet").open, true);
  assert.equal(page.node("audience-note").textContent, "Loading profiles…");
  assert.equal(page.node("audience-add").hidden, true);
  await settle();
  assert.equal(page.node("audience-note").textContent, "Couldn’t load profiles.");
  assert.equal(page.node("profile-retry").hidden, false);

  down = false;
  page.node("profile-retry").dispatch("click");
  await settle();
  assert.equal(page.node("profile-retry").hidden, true);
  assert.equal(page.node("audience-list").children.length, 3);
  for (const id of ["room-bar", "pref-profiles-row"]) assert.equal(page.node(id).hidden, false, id);

  // Without the sheet, the next connection tries again by itself.
  down = true;
  const other = open();
  await other.connect();
  down = false;
  await other.reconnect();
  assert.equal(other.node("pref-profile-name").textContent, "Playback settings apply to Everyone.");

  // A Brain without profiles still shows neither.
  const old = soloFixture({ extra: { "GET /api/v1/profiles": () => [404, { error: "not found" }] } }).open();
  await old.connect();
  for (const id of ["room-bar", "pref-profiles-row"]) assert.equal(old.node(id).hidden, true, id);
});

test("After the Brain restarts, a browser's own viewer is checked again as soon as it reconnects", async () => {
  for (const tvs of ["none", "asleep"]) {
    const { brain, tv, KIDS, local, session, open } = soloFixture({ kept: { id: "profile:kids", name: "Kids" } });
    const devices = tvs === "none" ? [] : [tv];
    const page = open();
    await page.connect(devices);
    await page.choose("Dad");
    await page.enterPin("4829");
    const before = page.sent("/profiles").length;
    page.devices(devices);
    await settle();
    assert.equal(page.sent("/profiles").length, before, "an ordinary device list asks nothing");

    brain.token = "u".repeat(64); // what Dad's PIN proved is forgotten
    await page.reconnect(devices);
    assert.equal(page.node("room-bar-audience").textContent, "Kids");
    assert.equal(page.node("toast-text").textContent, "Dad needs its PIN again");
    assert.equal(session.has("velvet.solo_viewer"), false);

    brain.profiles = brain.profiles.filter((p) => p.id !== KIDS.id);
    await page.reconnect(devices);
    assert.equal(page.node("room-bar-audience").textContent, "Everyone");
    assert.equal(local.has("velvet.solo_viewer"), false);
  }
});

test("Diagnostics bind the viewer and discard pending responses on a room switch", async () => {
  const requests = [];
  const { connect, remote, node, setRoom } = profileFixture({
    "GET /api/v1/diagnostics": (_body, _calls, init) => new Promise(resolve => {
      requests.push({ headers: init.headers, finish: () => resolve([200, { slots: [], devices: [] }]) });
    }),
  });
  await connect(ALEX_AUDIENCE);
  remote.api.openSetupSheet("diagnostics");
  await settle();
  assert.equal(requests.at(-1).headers["X-Velvet-Device"], TV.device_id);
  assert.equal(requests.at(-1).headers["X-Velvet-Profile"], ALEX.id);
  requests.at(-1).finish();
  await settle();
  assert.equal(node("diag-copy").disabled, false);
  remote.api.setActiveSetupTab("diagnostics", { load: true });
  await settle();
  const previous = requests.at(-1);
  setRoom(null);
  assert.equal(node("diag-copy").disabled, true);
  previous.finish();
  await settle();
  assert.equal(node("diag-content").children.length, 0);
  assert.equal(requests.at(-1).headers["X-Velvet-Profile"], EVERYONE.id);
});

test("A same-viewer policy revision clears Diagnostics and rejects the old probe", async () => {
  const requests = [];
  const { connect, remote, node, roster } = profileFixture({
    "GET /api/v1/diagnostics": () => new Promise(resolve => {
      requests.push(() => resolve([200, { slots: [], devices: [] }]));
    }),
  });
  await connect(ALEX_AUDIENCE);
  remote.api.openSetupSheet("diagnostics");
  await settle();
  requests[0]();
  await settle();
  assert.equal(node("diag-copy").disabled, false);
  node("diag-probe").dispatch("click");
  await settle();
  assert.equal(requests.length, 2);
  roster.profiles = roster.profiles.map(p => p.id === ALEX.id ? { ...p, policy_rev: 1 } : p);
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(requests.length, 3);
  assert.equal(node("diag-content").children.length, 0);
  assert.equal(node("diag-copy").disabled, true);
  requests[1]();
  await settle();
  assert.equal(node("diag-copy").disabled, true);
  assert.equal(node("diag-content").children.length, 0);
  requests[2]();
  await settle();
  assert.equal(node("diag-copy").disabled, false);
});

test("Profiles bind the startup Throw once to the first room and discard late results on the next switch", async () => {
  const requests = [];
  let finish;
  const { connect, setRoom, remote, node } = profileFixture({
    "POST /api/v1/throw/resolve": (body, _calls, init) => new Promise((resolve) => {
      requests.push([body.input, init.headers["X-Velvet-Device"], init.headers["X-Velvet-Profile"]]);
      finish = () => resolve([200, { recognized: true, primary: MATRIX }]);
    }),
  }, { href: "http://127.0.0.1:7420/?throw=tt0111161" });
  await remote.api.applyLocationIntent();
  await w3aSettle(10);
  assert.deepEqual(requests, [], "no unbound request for Everyone");
  await connect(ALEX_AUDIENCE);
  setRoom(ALEX_AUDIENCE);
  await settle();
  assert.equal(node("search-sheet").open, true);
  assert.equal(remote.api.searchValue, "tt0111161");
  assert.deepEqual(requests, [["tt0111161", TV.device_id, ALEX.id]]);
  setRoom(null);
  finish();
  await settle();
  assert.equal(node("search-sheet").open, false);
  assert.equal(remote.api.searchValue, "");
  assert.equal(node("throw-card").hidden, true);
  assert.equal(requests.length, 1);
});

test("Profiles resolve the startup share with the latest confirmed roster even if the first read is still pending", async () => {
  const viewers = [];
  let first;
  const { remote, connect, node, roster } = profileFixture({
    "GET /api/v1/profiles": () => first
      ? [200, { ...roster, active_id: ALEX.id }]
      : new Promise((resolve) => { first = () => resolve([200, structuredClone(roster)]); }),
    "POST /api/v1/throw/resolve": (_body, _calls, init) => {
      viewers.push(init.headers["X-Velvet-Profile"]);
      return [200, { recognized: true, primary: MATRIX }];
    },
  }, { href: "http://127.0.0.1:7420/?throw=tt0111161" });
  await remote.api.applyLocationIntent();
  await connect();
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.deepEqual(viewers, [ALEX.id]);
  assert.equal(node("throw-card").dataset.state, "found");
  first();
  await settle();
  assert.deepEqual(viewers, [ALEX.id]);
  assert.equal(node("room-bar-audience").textContent, "Alex");
});

test("Profiles preserve unsubmitted startup prose through room binding without sending or reopening it", async () => {
  for (const dismissed of [false, true]) {
    const { connect, setRoom, remote, node, sent } = profileFixture({}, { href: "http://127.0.0.1:7420/?text=private%20note" });
    await remote.api.applyLocationIntent();
    if (dismissed) node("search-sheet").close();
    await connect(ALEX_AUDIENCE);
    assert.equal(node("search-sheet").open, !dismissed);
    if (!dismissed) {
      assert.equal(remote.api.searchValue, "private note");
      assert.equal(node("search-status").textContent, "Tap Search to look this up.");
    }
    assert.equal(sent("/throw/resolve").length + sent("/recall").length + sent("/search").length, 0);
    setRoom({ kind: "guest" });
    assert.equal(node("search-sheet").open, false);
    assert.equal(remote.api.searchValue, "");
  }
});

test("Profiles bind an early Search of shared prose once to the confirmed room", async () => {
  for (const dismiss of [false, true]) {
    let finish;
    const queries = [];
    const search = (_body, calls, init) => {
      queries.push([calls.at(-1).path, init.headers["X-Velvet-Device"], init.headers["X-Velvet-Profile"]]);
      return [200, []];
    };
    const { remote, node, connect, roster } = profileFixture({
      "GET /api/v1/profiles": () => new Promise((resolve) => {
        finish = () => resolve([200, { ...roster, active_id: ALEX.id }]);
      }),
      "GET /api/v1/recall": search,
      "GET /api/v1/search": search,
    }, { href: "http://127.0.0.1:7420/?text=shared%20title" });
    await remote.api.applyLocationIntent();
    node("search-form").dispatch("submit", { preventDefault() {} });
    await w3aSettle(10);
    assert.deepEqual(queries, [], "do not send the text under a provisional viewer");
    await connect();
    assert.equal(remote.api.searchValue, "shared title");
    assert.deepEqual(queries, []);
    if (dismiss) node("search-sheet").close();
    finish();
    await settle();
    assert.equal(node("search-sheet").open, !dismiss);
    assert.deepEqual(queries, dismiss ? [] : [
      ["/api/v1/recall?q=shared+title", TV.device_id, ALEX.id],
      ["/api/v1/search?q=shared+title", TV.device_id, ALEX.id],
    ]);
  }
});

test("Profiles ignore older room revisions during startup and Resume, and accept a restarted Brain", async () => {
  let finish;
  const { remote, node, roster, sent } = profileFixture({
    "GET /api/v1/profiles": () => finish ? [200, structuredClone(roster)]
      : new Promise((resolve) => { finish = () => resolve([200, structuredClone(roster)]); }),
    "POST /api/v1/throw/resolve": () => [200, { recognized: true, primary: GOT }],
  }, { href: "http://127.0.0.1:7420/?throw=tt0111161" });
  await remote.api.applyLocationIntent();
  await remote.api.connect();
  roster.active_id = ALEX.id;
  const report = (room_rev, audience, name = TV.name) => remote.socket.receive({
    type: "device_list", devices: [{ ...TV, name, room_rev, audience }],
  });
  report(23, ALEX_AUDIENCE);
  report(22, null);
  finish();
  await settle();
  assert.equal(sent("/profiles").length, 1);
  assert.equal(sent("/throw/resolve").length, 1);
  assert.equal(node("throw-card").dataset.state, "found");
  remote.api.openTitle(remote.api.titleFromItem(GOT));
  await settle();
  node("title-play").dispatch("click");
  report(23, ALEX_AUDIENCE, "Den");
  report(22, null);
  assert.equal(node("room-bar-room").textContent, "Den", "ticks at the same revision still apply");
  assert.equal(node("title-sheet").open, true);
  assert.equal(node("resume-sheet").open, true);
  node("resume-continue").dispatch("click");
  assert.equal(plays(remote)[0].viewer_id, ALEX.id);

  remote.socket.listeners.get("close")();
  await remote.api.connect();
  remote.socket.listeners.get("open")();
  roster.active_id = "household";
  report(1, null);
  await settle();
  assert.equal(node("room-bar-audience").textContent, "Everyone");
  assert.equal(node("title-sheet").open, false);
});

test("Profiles keep the HTTP-confirmed viewer through queued playback ticks and a shared Throw", async () => {
  for (const revision of [undefined, 0, 18, 19]) {
    const { remote, node, roster, sent } = profileFixture({
      "POST /api/v1/throw/resolve": () => [200, { recognized: true, primary: GOT }],
    }, { href: "http://127.0.0.1:7420/?throw=tt0111161" });
    await remote.api.applyLocationIntent();
    await remote.api.connect();
    roster.active_id = ALEX.id;
    if (revision !== undefined) roster.room_rev = revision === 0 ? 1 : 20;
    const report = (room_rev, audience, name = TV.name) => remote.socket.receive({
      type: "device_list", devices: [{ ...TV, room_rev, audience, name }],
    });
    report(revision === 0 ? 0 : 18, null);
    await settle();
    assert.equal(node("throw-card").dataset.state, "found");
    report(revision ?? 18, null);
    assert.equal(node("room-bar-audience").textContent, ALEX.name);
    report(roster.room_rev || 19, ALEX_AUDIENCE, "Den");
    await settle();
    assert.equal(node("room-bar-room").textContent, "Den");
    assert.equal(sent("/throw/resolve").length, 1);
    assert.equal(node("throw-card").dataset.state, "found");
    assert.equal(node("search-sheet").open, true);
  }
});

test("Profiles refresh the active room roster on profiles_changed without replacing a draft or accepting an older read", async () => {
  let older;
  const { connect, remote, node, roster, sent } = profileFixture({
    "GET /api/v1/profiles": () => {
      const data = structuredClone(roster);
      if (data.profiles[1].name === "Old") return new Promise((resolve) => { older = () => resolve([200, data]); });
      return [200, data];
    },
  });
  await connect(ALEX_AUDIENCE);
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[1].dispatch("click");
  node("profile-name").value = "Draft";
  node("profile-name").dispatch("input");
  roster.profiles[1] = { ...ALEX, name: "Old" };
  remote.socket.receive({ type: "profiles_changed" });
  roster.profiles[1] = { ...ALEX, name: "New", source_matching: "exact" };
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(node("room-bar-audience").textContent, "New");
  assert.equal(sent("/profiles").at(-1).path, "/api/v1/profiles?device_id=tv-1");
  older();
  await settle();
  assert.equal(node("room-bar-audience").textContent, "New");
  assert.equal(node("profile-editor").open, true);
  assert.equal(node("profile-name").value, "Draft");
  assert.equal(node("profile-matching").dataset.value, "balanced");
  assert.equal(sent("/profiles").filter((c) => c.method === "POST").length, 0);
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(roster.profiles.at(-1).name, "Draft");
  assert.equal(roster.profiles.at(-1).source_matching, "exact", "a rename cannot overwrite a newer policy on another phone");
  node("audience-list").children.at(-1).children[1].dispatch("click");
  assert.equal(node("profile-name").value, "Draft");
  assert.equal(node("profile-matching").dataset.value, "exact");
});

test("Profiles preserve stable identity through rename and handoff, with per-TV defaults and explicit deletion", async () => {
  const { remote, node, sent, connect, roster } = profileFixture();
  await connect(ALEX_AUDIENCE);
  node("room-bar").dispatch("click");
  await settle();
  const rows = () => node("audience-list").children;
  assert.equal(rows()[1].children[0].getAttribute("aria-checked"), "true");
  assert.equal(rows()[2].children.length, 1, "Guest night has no editor");
  rows()[1].children[1].dispatch("click");
  assert.equal(node("profile-editor").open, true);
  assert.equal(node("profile-matching").dataset.value, "balanced");
  node("profile-default").dispatch("click");
  await settle();
  assert.deepEqual(sent("/profiles/default")[0].body, { device_id: TV.device_id, profile_id: ALEX.id });
  assert.match(node("audience-note").textContent, /returns to Alex/);
  node("profile-name").value = "Alexa";
  node("profile-matching").dataset.value = "exact";
  node("profile-audio-mode").value = "dub";
  node("profile-audio-language").value = "en";
  node("profile-subtitle-language").value = "fr";
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  const saved = roster.profiles.find((p) => p.id === ALEX.id);
  assert.deepEqual(saved, { ...ALEX, name: "Alexa", audio_mode: "dub", audio_language: "en", subtitle_language: "fr", source_matching: "exact" });
  assert.equal(node("room-bar-audience").textContent, "Alexa");
  assert.equal(remote.api.viewerIdFor({ ...ALEX_AUDIENCE, name: "Alexa" }), ALEX.id);
  assert.equal(remote.api.viewerIdFor({ kind: "viewer", name: "Alexa" }), "viewer:alexa");
  rows().at(-1).children[1].dispatch("click");
  node("profile-delete").dispatch("click");
  assert.match(node("profile-confirm-message").textContent, /Media files stay untouched/);
  node("profile-confirm").close();
  await settle();
  assert.equal(sent("/profiles/delete").length, 0);
  node("profile-delete").dispatch("click");
  node("profile-proceed").dispatch("click");
  await settle();
  assert.deepEqual(sent("/profiles/delete")[0].body, { profile_id: ALEX.id, confirm: true });
  assert.equal(node("room-bar-audience").textContent, "Everyone");
  assert.equal(roster.default_id, "household");
});

test("Profiles import phone names explicitly, never auto-select a newly created viewer and support management without a TV", async () => {
  const { remote, node, sent, storage } = profileFixture({}, { preset: { "velvet.viewers": JSON.stringify(["Kim"]) } });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [] });
  await settle();
  node("room-bar").dispatch("click");
  await settle();
  assert.equal(node("audience-list").children[0].children[0].disabled, false);
  assert.equal(node("profile-imports").hidden, false);
  node("profile-import-list").children[0].dispatch("click");
  assert.equal(node("profile-name").value, "Kim");
  assert.equal(node("profile-default").hidden, true);
  assert.equal(sent("/profiles").filter((c) => c.method === "POST").length, 0);
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  const imported = sent("/profiles").find((c) => c.method === "POST").body;
  assert.equal(imported.name, "Kim");
  assert.equal(imported.import_legacy, true);
  assert.equal(Object.hasOwn(imported, "legacy_name"), false);
  assert.equal(imported.source_matching, "balanced");
  assert.equal(storage.get("velvet.viewers"), "[]");
  assert.equal(sent("/profiles/select").length, 0);
  node("profile-add").dispatch("click");
  node("profile-name").value = "Robin";
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(sent("/profiles").filter((c) => c.method === "POST").at(-1).body.import_legacy, undefined);
});

test("Profiles let colliding phone names import under another name and forget only the confirmed source", async () => {
  const names = ["Everyone", "Guest", "Guest night", "Alex", "Kim"];
  const { connect, node, sent, storage } = profileFixture({
    "POST /api/v1/profiles": (body) => body.name === "Alex"
      ? [409, { error: "name_in_use" }]
      : [200, { ...EVERYONE, id: "profile:new", name: body.name }],
  }, { preset: { "velvet.viewers": JSON.stringify(names) } });
  await connect();
  node("room-bar").dispatch("click");
  await settle();
  const imports = () => node("profile-import-list").children;
  assert.deepEqual(imports().map((button) => button.textContent), names.map((name) => `Import ${name}`));
  imports()[2].dispatch("click");
  assert.equal(node("profile-name").readOnly, false);
  node("profile-name").value = "Alex";
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("profile-editor").open, true);
  assert.deepEqual(JSON.parse(storage.get("velvet.viewers")), names);
  node("profile-name").value = "Taylor";
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  const body = sent("/profiles").filter((c) => c.method === "POST").at(-1).body;
  assert.equal(body.name, "Taylor");
  assert.equal(body.import_legacy, true);
  assert.equal(body.legacy_name, "Guest night");
  assert.deepEqual(JSON.parse(storage.get("velvet.viewers")), ["Everyone", "Guest", "Alex", "Kim"]);
  assert.equal(sent("/profiles/select").length, 0);
});

test("Profiles keep unchanged language choices out of edits and send explicit clears only for changed fields", async () => {
  for (const [audio, subtitle] of [[null, null], ["ja", "fr"]]) {
    const { connect, node, roster, sent } = profileFixture();
    roster.profiles[1] = { ...ALEX, audio_language: audio, subtitle_language: subtitle };
    await connect();
    node("room-bar").dispatch("click");
    await settle();
    node("audience-list").children[1].children[1].dispatch("click");
    node("profile-name").value = "Alexa";
    node("profile-form").dispatch("submit", { preventDefault() {} });
    await settle();
    const posts = () => sent("/profiles").filter((c) => c.method === "POST");
    assert.equal(Object.hasOwn(posts()[0].body, "audio_language"), false);
    assert.equal(Object.hasOwn(posts()[0].body, "subtitle_language"), false);
    node("audience-list").children.at(-1).children[1].dispatch("click");
    node("profile-audio-language").value = audio ? "" : "ja";
    node("profile-form").dispatch("submit", { preventDefault() {} });
    await settle();
    assert.equal(posts()[1].body.audio_language, audio ? null : "ja");
    assert.equal(Object.hasOwn(posts()[1].body, "subtitle_language"), false);
  }
});

test("Profiles bind TV plays to the raw viewer, including Guest and legacy Unicode, only on supported Brains", async () => {
  for (const [audience, id] of [
    [ALEX_AUDIENCE, ALEX.id], [null, "household"], [{ kind: "guest" }, "guest"],
    [{ kind: "viewer", name: "Zoë" }, "viewer:zoë"],
  ]) {
    const { connect, node, remote } = profileFixture();
    await connect(audience);
    remote.api.openTitle(remote.api.titleFromItem(GOT));
    await settle();
    node("episode-list").children[0].children[0].dispatch("click");
    node("title-play").dispatch("click");
    node("resume-continue").dispatch("click");
    assert.deepEqual(plays(remote).map((p) => [p.viewer_id, p.episode, p.start_secs]), [[id, 1, undefined], [id, 2, 960]]);
  }
  const older = profileFixture({ "GET /api/v1/profiles": () => [404, {}] });
  await older.connect({ kind: "guest" });
  older.remote.api.openTitle(older.remote.api.titleFromItem(MATRIX));
  older.node("title-play").dispatch("click");
  assert.equal(Object.hasOwn(plays(older.remote)[0], "viewer_id"), false);
});

test("Profiles keep the TV play guard while the new room's roster is still loading", async () => {
  let confirmRoom;
  const { connect, node, remote, roster } = profileFixture({
    "GET /api/v1/profiles": (_body, calls) => calls.at(-1).path.endsWith("device_id=tv-2")
      ? new Promise((resolve) => { confirmRoom = () => resolve([200, { ...roster, active_id: "guest" }]); })
      : [200, structuredClone(roster)],
  });
  await connect(ALEX_AUDIENCE);
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, device_id: "tv-2", audience: { kind: "guest" } }] });
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  node("title-play").dispatch("click"); // acknowledge the change of TV
  assert.equal(plays(remote).length, 0);
  node("title-play").dispatch("click");
  assert.equal(plays(remote)[0].target_device_id, "tv-2");
  assert.equal(plays(remote)[0].viewer_id, "guest");
  confirmRoom();
  await settle();
});

test("Profiles guard Resume with the room audience during a delayed or failed first roster", async () => {
  for (const [audience, viewer] of [
    [ALEX_AUDIENCE, ALEX.id], [null, "household"], [{ kind: "guest" }, "guest"],
    [{ kind: "viewer", name: "Zoë" }, "viewer:zoë"],
  ]) {
    let fail;
    const { remote, node, connect } = profileFixture({
      "GET /api/v1/profiles": () => new Promise((resolve) => { fail = () => resolve([503, {}]); }),
    });
    await connect(audience);
    remote.api.openTitle(remote.api.titleFromItem(GOT));
    await settle();
    node("title-play").dispatch("click");
    node("resume-continue").dispatch("click");
    fail();
    await settle();
    node("title-play").dispatch("click");
    node("resume-restart").dispatch("click");
    assert.deepEqual(plays(remote).map((p) => [p.viewer_id, p.start_secs]), [[viewer, 960], [viewer, 0]]);
  }
});

test("Profiles stop and switch requires consent and a matching room, including a device_list before the HTTP ack", async () => {
  const harness = profileFixture({
    "POST /api/v1/profiles/select": async () => {
      harness.setRoom(ALEX_AUDIENCE);
      await settle();
      return [200, structuredClone(harness.roster)];
    },
  });
  const { connect, node, sent } = harness;
  await connect(null, PLAYING);
  node("room-bar").dispatch("click");
  await settle();
  const selectAlex = () => node("audience-list").children[1].children[0].dispatch("click");
  selectAlex();
  assert.equal(node("profile-proceed").textContent, "Stop and switch");
  node("profile-confirm").close();
  await settle();
  assert.equal(sent("/profiles/select").length, 0);
  selectAlex();
  node("profile-proceed").dispatch("click");
  await settle(32);
  assert.deepEqual(sent("/profiles/select")[0].body, {
    device_id: TV.device_id, expected_profile_id: "household", profile_id: ALEX.id, stop_playback: true,
  });
  assert.equal(node("room-bar-audience").textContent, "Alex");
  assert.equal(node("audience-sheet").open, false);
});

test("Profiles prompt on a late playback conflict and never switch after an unconfirmed stop", async () => {
  const { connect, node, sent } = profileFixture({
    "POST /api/v1/profiles/select": (body) => [409, { error: body.stop_playback ? "stop_unconfirmed" : "playback_active" }],
  });
  await connect();
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  await settle();
  assert.equal(node("profile-confirm").open, true);
  assert.equal(node("room-bar-audience").textContent, "Everyone");
  node("profile-proceed").dispatch("click");
  await settle();
  assert.deepEqual(sent("/profiles/select").map((c) => c.body.stop_playback), [false, true]);
  assert.equal(node("room-bar-audience").textContent, "Everyone");
  assert.equal(node("audience-sheet").open, true);
  assert.match(node("toast-text").textContent, /confirmed the stop/);
});

test("Profiles recover from a missed room change without replaying the previous viewer’s write", async () => {
  const { remote, node, connect, sent, roster } = profileFixture({
    "POST /api/v1/saved": () => {
      roster.active_id = ALEX.id;
      return [409, { error: "profile_changed" }];
    },
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  node("title-saved").dispatch("click");
  await settle();
  assert.equal(sent("/saved").length, 1);
  assert.equal(node("title-sheet").open, false);
  assert.equal(node("room-bar-audience").textContent, "Alex");
});

test("Profiles send a non-ASCII temporary name as one encoded room guard", async () => {
  const headers = [];
  const { connect, remote } = profileFixture({
    "GET /api/v1/home": (_body, _calls, init) => {
      headers.push(init.headers);
      return [200, { rails: [] }];
    },
  });
  await connect({ kind: "viewer", name: "Zoë" });
  remote.api.setMode("browse");
  await settle();
  assert.equal(headers.at(-1)["X-Velvet-Profile"], "utf8:viewer%3Azo%C3%AB");
});

test("Profiles keep explicit legacy imports when the room learns the new ID before the POST resolves", async () => {
  const legacy = { kind: "viewer", name: "Kim" };
  const imported = { ...EVERYONE, name: "Kim", id: "profile:kim" };
  const { node, storage, setRoom, roster, connect, sent } = profileFixture({
    "POST /api/v1/profiles": async () => {
      roster.profiles.push(imported);
      setRoom({ ...legacy, profile_id: imported.id });
      await settle();
      return [200, imported];
    },
  }, { preset: { "velvet.viewers": JSON.stringify(["Kim"]) } });
  await connect(legacy);
  node("room-bar").dispatch("click");
  await settle();
  assert.match(node("audience-room").textContent, /Kim/);
  node("profile-import-list").children[0].dispatch("click");
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle(48);
  assert.equal(storage.get("velvet.viewers"), "[]");
  assert.equal(node("profile-imports").hidden, true);
  assert.equal(node("audience-list").children.at(-1).children[0].getAttribute("aria-checked"), "true");
  assert.equal(sent("/profiles/select").length, 0);
});

test("Profiles retire only the imported phone name after a successful late reply in another viewer's room", async () => {
  for (const success of [true, false]) {
    let finish;
    const { node, storage, setRoom, connect, sent } = profileFixture({
      "POST /api/v1/profiles": () => new Promise((resolve) => {
        finish = () => resolve(success ? [200, { ...EVERYONE, id: "profile:kim", name: "Kimberly" }] : [409, {}]);
      }),
    }, { preset: { "velvet.viewers": JSON.stringify(["Kim", "Mo"]) } });
    await connect();
    node("room-bar").dispatch("click");
    await settle();
    node("profile-import-list").children[0].dispatch("click");
    node("profile-name").value = "Kimberly";
    node("profile-form").dispatch("submit", { preventDefault() {} });
    setRoom(ALEX_AUDIENCE);
    await settle();
    const reads = sent("/profiles").length;
    finish();
    await settle();
    const remaining = success ? ["Mo"] : ["Kim", "Mo"];
    assert.deepEqual(JSON.parse(storage.get("velvet.viewers")), remaining);
    assert.deepEqual([...node("profile-import-list").children].map((n) => n.textContent), remaining.map((n) => `Import ${n}`));
    assert.equal(node("room-bar-audience").textContent, "Alex");
    assert.equal(sent("/profiles").length, reads, "the old editor cannot refresh the new room");
    assert.equal(sent("/profiles/select").length, 0);
  }
});

test("Profiles reject old Saved, Radar and preference responses even after a switch back, and filter live events by viewer", async () => {
  const pending = [];
  const captured = [];
  const blocked = (result) => async (_body, _calls, init) => {
    captured.push(init.headers);
    await new Promise((resolve) => pending.push(resolve));
    return [200, result];
  };
  const { remote, node, connect, setRoom, storage } = profileFixture({
    "GET /api/v1/feed/saved_all": blocked({ items: [MATRIX], page: 1 }),
    "GET /api/v1/radar": blocked({ items: [{ media_id: MATRIX.id, mode: "copy", state: "ready", confidence: "confirmed", newly_ready: true }] }),
    "POST /api/v1/playback/prefs": blocked({ subtitle_lang: "ja", rev: 999 }),
  });
  await connect(ALEX_AUDIENCE);
  const saving = remote.api.patchPlaybackPrefs({ subtitle_lang: "ja" });
  const feed = remote.api.loadFeed("saved_all");
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  assert.equal(pending.length, 3);
  for (const headers of captured) {
    assert.equal(headers["X-Velvet-Device"], TV.device_id);
    assert.equal(headers["X-Velvet-Profile"], ALEX.id);
    assert.equal(headers["X-Velvet-Setup-Token"], undefined);
  }
  assert.equal(storage.has("velvet.playback_prefs"), false);
  setRoom(null);
  assert.equal(node("title-sheet").open, false);
  setRoom(ALEX_AUDIENCE);
  for (const resolve of pending) resolve();
  await Promise.all([saving, feed]);
  await settle();
  assert.equal(node("browse-grid").children.length, 0);
  assert.equal(remote.api.playbackPrefsView.subtitle_lang, "device_default");
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  assert.equal(node("radar-dismiss").hidden !== false || node("title-radar").hidden, true);
  const save = { type: "saved_changed", media_id: MATRIX.id, saved: true };
  remote.socket.receive(save);
  remote.socket.receive({ ...save, viewer_id: "profile:2" });
  assert.equal(node("title-saved").dataset.saved, "false");
  remote.socket.receive({ ...save, viewer_id: ALEX.id });
  assert.equal(node("title-saved").dataset.saved, "true");
  pending.at(-1)();
  await settle();
});

test("Watch Here keeps its lease after an external profile switch and ignores unrelated movement on the same episode", async () => {
  const session = { ...SESSION, audience: ALEX_AUDIENCE };
  const headers = [];
  const plans = [];
  const capture = (handler) => (body, calls, init) => {
    plans.push([init.headers["X-Velvet-Device"], init.headers["X-Velvet-Profile"]]);
    return handler(body, calls, init);
  };
  const { connect, node, setRoom, video, remote, sent } = profileFixture(catchRoutes({
    "POST /api/v1/plans": capture(catchRoutes()["POST /api/v1/plans"]),
    "POST /api/v1/plans/p-catch/commit": capture(() => [200, { state: "confirmed", watch: session }]),
    "POST /api/v1/plans/p-throw/commit": capture(() => [409, { error: "profile_changed" }]),
    "GET /api/v1/watch/s1": () => [200, session],
    "POST /api/v1/progress": (_body, _calls, init) => {
      headers.push(init.headers);
      return [200, { ok: true, applied: true }];
    },
  }));
  await connect(ALEX_AUDIENCE, PLAYING);
  node("catch-here").dispatch("click");
  await settle();
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  await settle();
  setRoom(null);
  remote.socket.receive({ type: "playhead_moved", media_id: session.media_id, season: session.season, episode: session.episode, viewer_id: "household", playback_id: "other" });
  remote.socket.receive({ type: "playhead_moved", media_id: session.media_id, season: session.season, episode: session.episode, playback_id: "other" });
  assert.equal(remote.api.watchState.claimed, true);
  assert.equal(node("room-bar-audience").textContent, "Alex");
  remote.api.setMode("browse");
  assert.equal(node("room-bar-audience").textContent, "Everyone");
  remote.api.setMode("remote");
  assert.equal(node("room-bar-audience").textContent, "Alex");
  video.dispatch("pause");
  await settle();
  assert.equal(sent("/progress").at(-1).body.viewer_id, ALEX.id);
  assert.equal(headers.at(-1)["X-Velvet-Profile"], undefined);
  assert.equal(headers.at(-1)["X-Velvet-Device"], undefined);
  node("watch-send").dispatch("click");
  await settle();
  // preview plan + catch commit + throw plan + throw commit (no redundant catch plan).
  assert.deepEqual(plans, Array.from({ length: 4 }, () => [TV.device_id, ALEX.id]));
  assert.equal(sent("/release").length, 0);
  assert.equal(remote.api.watchState.claimed, true);
  assert.match(node("toast-text").textContent, /Choose Alex on Living Room/);
});

test("Watch Here can send back after reselecting its own viewer and confirms only a TV stop", async () => {
  for (const playing of [null, PLAYING]) {
    const session = { ...SESSION, audience: ALEX_AUDIENCE };
    const { connect, node, setRoom, video, remote, sent, roster } = profileFixture(catchRoutes({
      "POST /api/v1/plans/p-catch/commit": () => [200, { state: "confirmed", watch: session }],
      "GET /api/v1/watch/s1": () => [200, session],
      "POST /api/v1/plans/p-throw/commit": () => roster.active_id === ALEX.id
        ? [200, { state: "confirmed" }] : [409, { error: "profile_changed" }],
    }));
    await connect(ALEX_AUDIENCE, PLAYING);
    node("catch-here").dispatch("click");
    await settle();
    video.dispatch("loadedmetadata");
    video.dispatch("playing");
    await settle();
    setRoom(null, playing);
    node("watch-send").dispatch("click");
    await settle();
    assert.match(node("toast-text").textContent, /Choose Alex/);
    node("room-bar").dispatch("click");
    await settle();
    node("audience-list").children[1].children[0].dispatch("click");
    assert.equal(node("profile-confirm").open, Boolean(playing));
    if (playing) {
      assert.match(node("profile-confirm-message").textContent, /Living Room/);
      assert.doesNotMatch(node("profile-confirm-message").textContent, /phone/);
      assert.equal(sent("/profiles/select").length, 0);
      node("profile-proceed").dispatch("click");
    }
    await settle();
    assert.equal(sent("/profiles/select")[0].body.stop_playback, Boolean(playing));
    assert.equal(sent("/release").length, 0);
    assert.equal(remote.api.watchState.session.sid, session.sid);
    assert.equal(remote.api.watchState.claimed, true);
    node("watch-send").dispatch("click");
    await settle();
    assert.equal(sent("/plans/p-throw/commit").length, 2);
    assert.equal(sent("/release").length, 1);
    assert.equal(remote.api.watchState.session, null);
  }
});

test("Profiles consent to stop the phone does not authorize a TV that started playing later", async () => {
  const { connect, node, remote, sent, roster } = profileFixture(catchRoutes({
    "POST /api/v1/watch": () => [200, SESSION],
    "POST /api/v1/profiles/select": (body) => {
      if (!body.stop_playback) return [409, { error: "playback_active" }];
      roster.active_id = body.profile_id;
      return [200, structuredClone(roster)];
    },
  }));
  await connect();
  await remote.api.watchHereTitle({ mediaId: MATRIX.id, kind: "movie" });
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  assert.match(node("profile-confirm-message").textContent, /this phone/);
  assert.doesNotMatch(node("profile-confirm-message").textContent, /Living Room/);
  node("profile-proceed").dispatch("click");
  await settle();
  assert.equal(sent("/profiles/select")[0].body.stop_playback, false);
  assert.equal(sent("/release").length, 0);
  assert.equal(node("profile-confirm").open, true);
  assert.match(node("profile-confirm-message").textContent, /this phone and Living Room/);
  node("profile-proceed").dispatch("click");
  await settle();
  assert.equal(sent("/profiles/select")[1].body.stop_playback, true);
  assert.equal(sent("/release").length, 1);
});

test("Stop and switch follows an opening Watch Here through first frame, without stopping a replacement", async () => {
  for (const start of ["before ack", "before consent", "after ack", "replacement", "during progress"]) {
    let open, select, finishProgress;
    const { connect, remote, node, sent, video, roster } = profileFixture(catchRoutes({
      "POST /api/v1/watch": () => open
        ? [200, { ...SESSION, sid: "s2", playback_id: "phone-2", url: "/api/v1/watch/s2/file" }]
        : new Promise((resolve) => { open = () => resolve([200, SESSION]); }),
      "POST /api/v1/profiles/select": ({ profile_id }) => new Promise((resolve) => {
        select = () => resolve([200, { ...roster, active_id: profile_id }]);
      }),
      "POST /api/v1/progress": () => start === "during progress" && !finishProgress
        ? new Promise((resolve) => { finishProgress = () => resolve([200, { applied: true }]); })
        : [200, { applied: true }],
    }));
    await connect();
    const opening = remote.api.watchHereTitle({ mediaId: GOT.id, kind: GOT.kind });
    node("room-bar").dispatch("click");
    await settle();
    node("audience-list").children[1].children[0].dispatch("click");
    assert.match(node("profile-confirm-message").textContent, /this phone/);
    const firstFrame = async () => {
      open();
      assert.equal(await opening, true);
      video.dispatch("loadedmetadata");
      video.dispatch("playing");
      await settle();
      assert.equal(remote.api.watchState.claimed, true);
    };
    if (start === "before consent") await firstFrame();
    node("profile-proceed").dispatch("click");
    assert.equal(sent("/profiles/select").length, 1, start);
    if (start !== "before consent" && start !== "after ack") await firstFrame();
    if (start === "replacement") {
      await remote.api.watchHereTitle({ mediaId: MATRIX.id, kind: MATRIX.kind });
    }
    select();
    await settle();
    if (start === "after ack") {
      open();
      assert.equal(await opening, false);
    } else if (start === "during progress") {
      const next = remote.api.watchHereTitle({ mediaId: MATRIX.id, kind: MATRIX.kind });
      finishProgress();
      assert.equal(await next, true, "an old final progress report cannot cancel the next start");
    }
    assert.deepEqual(sent("/release").map((c) => c.path.split("?")[0]), ["/api/v1/watch/s1/release"], start);
    if (start === "replacement" || start === "during progress") assert.equal(remote.api.watchState.session.sid, "s2");
    else {
      assert.equal(remote.api.watchState.session, null);
      assert.equal(remote.api.watchState.claimed, false);
      assert.equal(node("room-bar-audience").textContent, "Alex");
    }
  }
});

test("Watch Here starts under the named room or Everyone without a TV, never the last cached audience", async () => {
  for (const audience of [ALEX_AUDIENCE, null]) {
    let request;
    const { connect, remote, node } = profileFixture({
      "POST /api/v1/watch": (body, _calls, init) => {
        request = { body, headers: init.headers };
        return [200, { ...SESSION, audience: undefined, from_device: null }];
      },
    }, { preset: { "velvet.audience": JSON.stringify({ kind: "guest" }) } });
    if (audience) await connect(audience);
    else {
      await remote.api.connect();
      remote.socket.receive({ type: "device_list", devices: [] });
      await settle();
    }
    await remote.api.watchHereTitle({ mediaId: MATRIX.id, title: MATRIX.title, kind: "movie" });
    assert.deepEqual(request.body.audience, audience ?? { kind: "everyone" });
    assert.equal(request.headers["X-Velvet-Device"], audience ? TV.device_id : undefined);
    assert.equal(request.headers["X-Velvet-Profile"], audience ? ALEX.id : EVERYONE.id);
    assert.equal(remote.api.viewerIdFor(remote.api.watchState.session.audience), audience ? ALEX.id : EVERYONE.id);
    node("watch-stop").dispatch("click");
    await settle();
  }
});

test("Guest night offers playback without personal writes or Radar enrollments", async () => {
  const { remote, node, connect, sent } = profileFixture();
  await connect({ kind: "guest" });
  remote.api.openTitle(remote.api.titleFromItem({ ...MATRIX, saved: true }));
  await settle();
  for (const id of ["title-watched", "title-saved", "title-radar"]) assert.equal(node(id).hidden, true, id);
  node("title-saved").dispatch("click");
  node("title-watched").dispatch("click");
  node("radar-copy").dispatch("click");
  remote.api.openTitle(remote.api.titleFromItem(GOT));
  await settle();
  assert.equal(node("season-watched").hidden, true);
  node("season-watched").dispatch("click");
  await remote.api.patchPlaybackPrefs({ audio_lang: "fr" });
  assert.equal(sent("/saved").length + sent("/watched").length + sent("/radar").length + sent("/playback/prefs").length, 0);
});

test("Release Radar stays opt-in, trusts profile-driven newly_ready, and separates dismiss, stop and unsave", async () => {
  let matches = [];
  const posted = [];
  const likelySummary = "1080p copy · Likely compatible. Some details are inferred.";
  const fixture = profileFixture({
    "POST /api/v1/saved": (body) => [200, { ...body, ok: true }],
    "GET /api/v1/radar": () => [200, { items: matches }],
    "POST /api/v1/radar": (body, calls, init) => {
      posted.push({ body, viewer: init.headers["X-Velvet-Profile"] });
      if (body.mode === "stop") matches = [];
      else if (body.mode === "dismiss") matches = matches.map((row) => ({ ...row, newly_ready: false }));
      // Exact profile: Likely match stays ungraduated (`newly_ready: false`) until Confirmed.
      else matches = [{ ...body, newly_ready: false, state: "ready", confidence: "likely", summary: likelySummary, checked_at: 1796918400 }];
      return [200, { items: matches }];
    },
    "GET /api/v1/home": () => [200, { rails: [{ id: "continue-movies", items: [MATRIX] }] }],
  });
  const { connect, remote, node, sent } = fixture;
  await connect(ALEX_AUDIENCE);
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  assert.equal(node("title-radar").hidden, false);
  assert.equal(node("radar-season").hidden, true);
  node("title-saved").dispatch("click");
  await settle();
  assert.equal(posted.length, 0);
  assert.equal(sent("/saved").length, 1);
  node("radar-copy").dispatch("click");
  node("radar-copy").dispatch("click");
  await settle();
  assert.deepEqual(posted, [{ viewer: ALEX.id, body: { mode: "copy", media_id: MATRIX.id, kind: "movie", title: MATRIX.title } }]);
  assert.equal(node("radar-summary").textContent, "Likely match");
  assert.equal(node("radar-status").textContent, likelySummary);
  assert.match(node("radar-checked").textContent, /Last checked/);
  assert.equal(node("radar-dismiss").hidden, true);
  remote.api.setMode("browse");
  await settle();
  assert.equal(node("continue-rail").hidden, false);
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined, "ungraduated match does not light Saved dot");
  matches = matches.map((row) => ({ ...row, newly_ready: true, confidence: "confirmed", summary: "1080p copy · Confirmed for this TV." }));
  remote.socket.receive({ type: "radar_changed", viewer_id: "household" });
  await settle();
  assert.equal(node("radar-dismiss").hidden, true);
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("radar-dismiss").hidden, false);
  assert.equal(node("browse-section-saved").dataset.hasReady, "true");
  assert.equal(node("mode-browse").dataset.hasReady, "true");
  node("radar-dismiss").dispatch("click");
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  assert.equal(node("mode-browse").dataset.hasReady, undefined);
  assert.equal(node("radar-stop").hidden, false);
  assert.equal(node("radar-dismiss").hidden, true);
  assert.equal(node("title-saved").dataset.saved, "true");
  node("radar-stop").dispatch("click");
  await settle();
  assert.equal(node("radar-summary").textContent, "Off");
  assert.equal(node("title-saved").dataset.saved, "true");
  assert.deepEqual(posted.map(({ body }) => body.mode), ["copy", "dismiss", "stop"]);
  assert.equal(Object.hasOwn(posted[1].body, "revision"), false, "older Radar entries have no revision");
  node("radar-copy").dispatch("click");
  await settle();
  remote.socket.receive({ type: "saved_changed", viewer_id: ALEX.id, media_id: MATRIX.id, saved: false });
  assert.equal(node("radar-summary").textContent, "Off");
  assert.equal(node("title-saved").dataset.saved, "false");
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
});

test("Release Radar waits for a series target and preserves an enrollment across a late movie detail response", async () => {
  let series, film;
  const { connect, remote, node, sent } = profileFixture({
    "GET /api/v1/series/1399": () => new Promise((resolve) => { series = () => resolve([200, GOT_DETAIL]); }),
    "GET /api/v1/media/movie%3A603": () => new Promise((resolve) => { film = () => resolve([200, MATRIX]); }),
    "POST /api/v1/radar": (body) => [200, { items: [{ ...body, state: "waiting", confidence: "unknown" }] }],
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(GOT));
  await settle();
  assert.equal(node("radar-copy").hidden, true);
  node("radar-copy").dispatch("click");
  assert.equal(sent("/radar").filter((r) => r.method === "POST").length, 0);
  series();
  await settle();
  assert.equal(node("radar-copy").hidden, false);
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(node("title-saved").dataset.saved, "true");
  film();
  await settle();
  assert.equal(node("title-saved").dataset.saved, "true");
  assert.equal(node("radar-summary").textContent, "Waiting");
});

test("Release Radar targets the selected series season, defaults to next unwatched, and only sends an explicit episode on request", async () => {
  const posted = [];
  const { remote, node, connect } = profileFixture({
    "GET /api/v1/series/1399": () => [200, {
      ...GOT_DETAIL, seasons: [...GOT_DETAIL.seasons, { season_number: 2, episode_count: 8 }, { season_number: 0, episode_count: 1 }],
    }],
    "GET /api/v1/series/1399/season/2": () => [200, { episodes: [{ season: 2, episode: 1, title: "Pilot" }] }],
    "GET /api/v1/series/1399/season/0": () => [200, { episodes: [] }],
    "POST /api/v1/radar": (body) => {
      posted.push(body);
      return [200, { items: body.mode === "stop" ? [] : [{ ...body, state: "found", summary: "Audio unconfirmed", found: 7, total: 8 }] }];
    },
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(GOT));
  await settle();
  node("radar-copy").dispatch("click");
  await settle();
  assert.deepEqual(posted[0], { mode: "copy", title: GOT.title, kind: GOT.kind, media_id: GOT.id, season: 1 });
  assert.equal(node("title-saved").dataset.saved, "true");
  node("radar-stop").dispatch("click");
  await settle();
  node("radar-episode").value = node("radar-episode").children[3].value;
  node("radar-episode").dispatch("change");
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(posted[2].episode, 3);
  node("radar-stop").dispatch("click");
  await settle();
  node("season-pills").children[1].dispatch("click");
  await settle();
  assert.equal(node("radar-episode").value, "");
  node("radar-season").dispatch("click");
  await settle();
  assert.deepEqual(posted.at(-1), { mode: "season", season: 2, kind: GOT.kind, title: GOT.title, media_id: GOT.id });
  assert.equal(node("radar-summary").textContent, "7 of 8 found");
  assert.match(node("radar-status").textContent, /Season 2.*Audio unconfirmed/);
  node("radar-stop").dispatch("click");
  await settle();
  node("season-pills").children[2].dispatch("click");
  await settle();
  assert.equal(node("radar-season").hidden, true);
  assert.equal(node("radar-copy").hidden, true);
});

test("Release Radar preserves the selected anime cour and never labels a sibling release as confirmed", async () => {
  const anime = { id: "al:10", kind: "anime", title: "River" };
  const { remote, node, connect, sent } = profileFixture({
    "GET /api/v1/works/by-media/al%3A10": () => [200, {
      item: anime, active_work_id: 11, work_id: 10,
      spine: [
        { work_id: 10, media_id: "al:10", label: "Part 1", title: "River", entity_kind: "cour", episode_count: 3 },
        { work_id: 11, media_id: "al:11", label: "Part 2", title: "River II", entity_kind: "cour", episode_count: 4 },
      ],
      units: [{ unit: 1, title: "Over the falls" }],
    }],
    "GET /api/v1/radar": () => [200, { items: [{ media_id: "al:10", work_id: 10, mode: "season", state: "ready", confidence: "confirmed", newly_ready: true }] }],
    "POST /api/v1/radar": (body) => [200, { items: [{ ...body, state: "ready", confidence: "confirmed", summary: "All four episodes" }] }],
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(anime));
  await settle();
  assert.equal(node("radar-summary").textContent, "Off");
  node("radar-season").dispatch("click");
  await settle();
  assert.deepEqual(sent("/radar").at(-1).body, { media_id: "al:11", work_id: 11, kind: "anime", mode: "season", title: "River II", season: 1 });
  assert.equal(node("radar-summary").textContent, "Confirmed");
});

const RIVER = { id: "anime:123", kind: "anime", title: "River II", work_id: 11 };
const RIVER_WORK = {
  item: { ...RIVER, id: "al:987" }, work_id: 11, active_work_id: 10,
  spine: [
    { work_id: 10, media_id: "al:986", label: "Part 1", title: "River", entity_kind: "cour", episode_count: 3 },
    { work_id: 11, media_id: "al:987", label: "Part 2", title: "River II", entity_kind: "cour", episode_count: 4 },
  ],
  next_up: { work_id: 10, unit: 2, is_resume: true, resume_secs: 210 },
  units: [{ unit: 2, title: "Last time" }, { unit: 3, title: "Wrong part" }],
};
const RIVER_READY = {
  media_id: "al:987", work_id: 11, kind: "anime", title: "River II", mode: "copy", season: 1, episode: 3,
  newly_ready: true, state: "ready", confidence: "confirmed",
};

test("Release Radar refreshes expired results on the first same-room list after reconnect", async () => {
  let current = RIVER_READY, stale;
  const { remote, node, connect, sent, setRoom } = profileFixture({
    "GET /api/v1/home": () => [200, { rails: [] }],
    "GET /api/v1/radar": () => current ? [200, { items: [current] }]
      : new Promise((resolve) => { stale = () => resolve([200, { items: [RIVER_READY] }]); }),
  });
  await connect(ALEX_AUDIENCE);
  remote.api.setMode("browse");
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, "true");
  assert.equal(node("mode-browse").dataset.hasReady, "true");
  current = null;
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  remote.socket.listeners.get("close")();
  current = { ...RIVER_READY, state: "waiting", newly_ready: false };
  await remote.api.connect();
  remote.socket.listeners.get("open")();
  setRoom(ALEX_AUDIENCE);
  await settle();
  stale();
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  assert.equal(sent("/radar").length, 3);
  setRoom(ALEX_AUDIENCE);
  await settle();
  assert.equal(sent("/radar").length, 3, "ordinary playback ticks do not poll Radar");
  current = RIVER_READY;
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, "true", "later pushes still light the Saved dot");
});

test("Release Radar opens Newly Ready from Saved on the exact work and unit through watched refresh, prints and Play", async () => {
  for (const id of ["al:987", "anime:123"]) {
    const { remote, node, connect, sent } = profileFixture({
      "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [{ ...RIVER, id, saved: true }] }],
      "GET /api/v1/radar": () => [200, { items: [RIVER_READY] }],
      [`GET /api/v1/works/by-media/${encodeURIComponent(id)}`]: () => [200, {
        ...RIVER_WORK, work_id: 10, item: { ...RIVER, id: "al:986", work_id: 10, title: "River" },
      }],
      "GET /api/v1/works/11": () => [200, { ...RIVER_WORK, item: { ...RIVER_WORK.item, saved: true } }],
      "GET /api/v1/works/11/units": () => [200, { units: [{ unit: 3, title: "Right part" }], total: 3 }],
      "GET /api/v1/works/10/units": () => [200, { units: RIVER_WORK.units, total: 3 }],
    });
    await connect(ALEX_AUDIENCE);
    remote.api.setMode("browse");
    remote.api.selectSection("saved", { force: true });
    await settle();
    assert.equal(node("browse-grid").children[0].dataset.radar, "ready");
    node("browse-grid").children[0].children[0].dispatch("click");
    await settle();
    const checkTarget = () => {
      assert.equal(node("title-heading").textContent, "River II");
      assert.equal(node("title-saved-label").textContent, "Saved");
      assert.equal(node("season-pills").children[1].getAttribute("aria-checked"), "true");
      assert.equal(remote.api.detailView().selectedKey, "w11u3");
      assert.equal(node("radar-summary").textContent, "Confirmed");
      assert.equal(node("title-play-label").textContent, "Play on Living Room · Part 2 · E03");
    };
    checkTarget();
    remote.socket.receive({ type: "watched_changed", viewer_id: ALEX.id, work_id: 11, scope: "season" });
    await settle();
    checkTarget();
    assert.equal(sent("/works/11").length, 2, "detail and Up Next use the exact arrival work");
    assert.equal(sent(`/works/by-media/${encodeURIComponent(id)}`).length, 0);
    node("title-sources").dispatch("click");
    await settle();
    const print = sent("/streams/resolve").at(-1).body;
    assert.deepEqual([print.media_id, print.work_id, print.unit, print.season, print.episode], ["al:987", 11, 3, 1, 3]);
    node("prints-sheet").close();
    node("title-play").dispatch("click");
    assert.deepEqual(plays(remote).at(-1), {
      type: "play_media", viewer_id: ALEX.id, target_device_id: TV.device_id,
      media_id: "al:987", season: 1, episode: 3, stream_id: null,
    });
    node("season-pills").children[0].dispatch("click");
    await settle();
    assert.equal(remote.api.detailView().selectedKey, null, "Part 1 E03 is a different episode");
    assert.equal(node("radar-summary").textContent, "Off");
  }
});

test("Release Radar keeps a Newly Ready full season on that season when Up Next is elsewhere", async () => {
  const { remote, node, connect } = profileFixture({
    "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [{ ...GOT, saved: true }] }],
    "GET /api/v1/radar": () => [200, { items: [{
      ...RIVER_READY, media_id: GOT.id, kind: GOT.kind, title: GOT.title, work_id: null, mode: "season", season: 2, episode: null,
    }] }],
    "GET /api/v1/series/1399": () => [200, { ...GOT_DETAIL, seasons: [...GOT_DETAIL.seasons, { season_number: 2, episode_count: 3 }] }],
    "GET /api/v1/series/1399/season/2": () => [200, { episodes: [{ season: 2, episode: 1, title: "New season" }] }],
  });
  await connect();
  remote.api.setMode("browse");
  remote.api.selectSection("saved", { force: true });
  await settle();
  node("browse-grid").children[0].children[0].dispatch("click");
  await settle();
  remote.socket.receive({ type: "watched_changed", media_id: GOT.id, scope: "season" });
  await settle();
  assert.equal(node("season-pills").children[1].getAttribute("aria-checked"), "true");
  assert.equal(node("title-play-label").textContent, "Play on Living Room · S02 · E01");
  node("title-play").dispatch("click");
  assert.equal(plays(remote)[0].season, 2);
  assert.equal(plays(remote)[0].episode, 1);
});

test("the track chips show the language only and read the full track aloud", async () => {
  const { remote, connect, setRoom, node } = profileFixture();
  const buttons = {};
  for (const id of ["audio-track-value", "subtitle-track-value"]) {
    const attrs = new Map();
    buttons[id] = attrs;
    node(id).closest = () => ({ getAttribute: (k) => attrs.get(k) ?? null, setAttribute: (k, v) => attrs.set(k, v), removeAttribute: (k) => attrs.delete(k) });
  }
  await connect(null, { ...PLAYING, audio_track: "Hindi · DD+ 5.1 Atmos", subtitle_track: "English · SDH" });
  assert.equal(node("audio-track-value").textContent, "Hindi");
  assert.equal(node("subtitle-track-value").textContent, "English");
  assert.equal(buttons["audio-track-value"].get("aria-label"), "Next audio track. Now Hindi · DD+ 5.1 Atmos");
  assert.equal(buttons["subtitle-track-value"].get("aria-label"), "Next subtitle track. Now English · SDH");
  setRoom(null, { ...PLAYING, audio_track: "Japanese", subtitle_track: null });
  assert.equal(node("audio-track-value").textContent, "Japanese");
  assert.equal(node("subtitle-track-value").hidden, true);
  assert.equal(buttons["subtitle-track-value"].get("aria-label"), "Next subtitle track");
  assert.ok(remote);
});

test("without a length from the TV the progress bar claims no position, and recovers when the length arrives", async () => {
  const { connect, setRoom, node } = profileFixture();
  const playing = { ...PLAYING, position_secs: 612, paused: true };
  await connect(null, { ...playing, duration_secs: 0 });
  assert.equal(node("scrub").value, "0", "the dot is not pinned to the far end");
  assert.equal(node("scrub").disabled, true);
  assert.equal(node("scrub-ruler").dataset.length, "unknown");
  assert.equal(node("time-position").textContent, "10:12", "elapsed time still shows");
  assert.equal(node("scrub").getAttribute("aria-valuetext"), "10:12");
  setRoom(null, { ...playing, duration_secs: 1470 });
  assert.equal(node("scrub").value, "612");
  assert.equal(node("scrub").disabled, false);
  assert.equal(node("scrub-ruler").dataset.length, undefined);
  assert.equal(node("scrub").getAttribute("aria-valuetext"), "10:12 of 24:30");
});

test("a title opens without scrolling the page: only the season row moves, and a tight Play label keeps the episode", async () => {
  const { connect, node, remote } = profileFixture({
    "GET /api/v1/series/1399": () => [200, { ...GOT_DETAIL, seasons: [...GOT_DETAIL.seasons, { season_number: 2, episode_count: 3 }] }],
    "GET /api/v1/series/1399/season/2": () => [200, { episodes: [{ season: 2, episode: 1, title: "New season" }] }],
  });
  await connect();
  const label = node("title-play-label");
  label.clientWidth = 120;
  Object.defineProperty(label, "scrollWidth", { configurable: true, get: () => label.textContent.length * 8 });
  remote.api.openTitle(remote.api.titleFromItem(GOT));
  await settle();
  const row = node("season-pills");
  row.scrollLeft = 0;
  row.getBoundingClientRect = () => ({ left: 0, right: 200 });
  let pageScrolls = 0;
  row.children.forEach((pill, i) => {
    pill.scrollIntoView = () => { pageScrolls += 1; };
    pill.getBoundingClientRect = () => ({ left: i * 180, right: i * 180 + 90 });
  });
  row.children[1].dispatch("click");
  await settle();
  assert.equal(row.scrollLeft, 70);
  assert.equal(pageScrolls, 0);
  assert.match(label.textContent, /^Resume on TV · S1 E2$/);
  assert.match(node("title-play").getAttribute("aria-label"), /^Resume on Living Room · S01 · E02/);
});

test("Newly Ready starts the followed season on the same first unwatched episode as the TV", async () => {
  for (const [homeSeason, expected] of [[2, 2], [1, 1]]) {
    const card = { ...GOT, saved: true, up_next: { season: homeSeason, episode: 2 } };
    const { remote, node, connect, sent } = profileFixture({
      "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [card] }],
      "GET /api/v1/radar": () => [200, { items: [{
        ...RIVER_READY, media_id: GOT.id, kind: GOT.kind, title: GOT.title, work_id: null, mode: "season", season: 2, episode: null,
      }] }],
      "GET /api/v1/series/1399": () => [200, { ...GOT_DETAIL, seasons: [...GOT_DETAIL.seasons, { season_number: 2, episode_count: 3 }] }],
      "GET /api/v1/series/1399/season/2": () => [200, { episodes: [
        { season: 2, episode: 1, title: "Premiere" }, { season: 2, episode: 2, title: "Next episode" },
      ] }],
    });
    await connect();
    remote.api.setMode("browse");
    remote.api.selectSection("saved", { force: true });
    await settle();
    node("browse-grid").children[0].children[0].dispatch("click");
    await settle();
    assert.equal(node("title-play-label").textContent, `Play on Living Room · S02 · E0${expected}`);
    node("title-sources").dispatch("click");
    await settle();
    const target = sent("/streams/resolve").at(-1).body;
    assert.deepEqual([target.season, target.episode], [2, expected]);
    node("prints-sheet").close();
    node("title-play").dispatch("click");
    assert.deepEqual([plays(remote)[0].season, plays(remote)[0].episode], [2, expected]);
  }
});

test("Release Radar reconciles Saved under the same work across TMDb and AniList aliases without touching sibling parts", async () => {
  const sibling = { ...RIVER_READY, media_id: "al:986", work_id: 10, episode: 2 };
  const { remote, node, connect, sent } = profileFixture({
    "GET /api/v1/works/by-media/anime%3A123": () => [200, { ...RIVER_WORK, active_work_id: 11 }],
    "GET /api/v1/works/10/units": () => [200, { units: RIVER_WORK.units }],
    "GET /api/v1/works/11/units": () => [200, { units: [] }],
    "GET /api/v1/radar": () => [200, { items: [sibling] }],
    "POST /api/v1/radar": (body) => [200, { items: [sibling, { ...body, state: "waiting" }] }],
    "POST /api/v1/saved": (body) => [200, { ...body, canonical_key: "al:987" }],
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(RIVER));
  await settle();
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(sent("/radar").at(-1).body.media_id, "al:987");
  assert.equal(node("title-saved-label").textContent, "Saved");
  assert.equal(node("radar-summary").textContent, "Waiting");
  node("title-saved").dispatch("click");
  await settle();
  assert.equal(sent("/saved")[0].body.media_id, RIVER.id);
  assert.equal(sent("/saved")[0].body.work_id, RIVER.work_id);
  assert.equal(sent("/saved")[0].body.saved, false);
  assert.equal(node("radar-summary").textContent, "Off");
  node("season-pills").children[0].dispatch("click");
  await settle();
  assert.equal(node("radar-summary").textContent, "Confirmed");
  assert.equal(node("title-saved-label").textContent, "Save");
  node("season-pills").children[1].dispatch("click");
  await settle();
  remote.socket.receive({ type: "saved_changed", media_id: "al:987", canonical_key: "al:987", saved: true });
  assert.equal(node("title-saved-label").textContent, "Saved");
});

test("Release Radar uses Brain's canonical Saved key when another phone removes a title by an unknown alias", async () => {
  const { remote, connect, node } = profileFixture({
    "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [{ ...RIVER, saved: true }] }],
    "GET /api/v1/radar": () => [200, { items: [RIVER_READY] }],
    "GET /api/v1/works/11": () => [200, {
      ...RIVER_WORK, active_work_id: 11, item: { ...RIVER_WORK.item, saved: true },
    }],
  });
  await connect();
  remote.api.setMode("browse");
  remote.api.selectSection("saved", { force: true });
  await settle();
  node("browse-grid").children[0].children[0].dispatch("click");
  await settle();
  assert.equal(node("title-saved-label").textContent, "Saved");
  remote.socket.receive({ type: "saved_changed", media_id: "work:11", canonical_key: "al:987", saved: false });
  assert.equal(node("title-saved-label").textContent, "Save");
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  assert.equal(node("radar-summary").textContent, "Off");
});

test("Saved Radar shelf exposes media sub-filters and opening a graduated title auto-acknowledges on Detail", async () => {
  let radarItems = [
    { media_id: MATRIX.id, kind: "movie", title: MATRIX.title, mode: "copy", state: "ready", confidence: "likely", newly_ready: true, revision: "rev-m1", summary: "Likely match available" },
    { media_id: GOT.id, kind: "series", title: GOT.title, mode: "season", season: 2, state: "waiting", confidence: "none", newly_ready: false, revision: "rev-g2", summary: "Waiting" },
  ];
  const dismissed = [];
  const { remote, connect, node, sent } = profileFixture({
    "GET /api/v1/radar": () => [200, { items: structuredClone(radarItems) }],
    "POST /api/v1/radar": (body) => {
      if (body.mode === "dismiss") {
        dismissed.push(body);
        radarItems = radarItems.map((r) => (r.media_id === body.media_id ? { ...r, newly_ready: false } : r));
      }
      return [200, { items: structuredClone(radarItems) }];
    },
    "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [{ ...MATRIX, saved: true }] }],
    "GET /api/v1/feed/radar_all": () => [200, { feed: "radar_all", page: 1, has_more: false, items: [{ ...GOT, saved: true }] }],
    "GET /api/v1/feed/radar_tv": () => [200, { feed: "radar_tv", page: 1, has_more: false, items: [{ ...GOT, saved: true }] }],
  });
  await connect(ALEX_AUDIENCE);
  remote.api.setMode("browse");
  remote.api.selectSection("saved", { force: true });
  await settle();
  // Saved groups: All, Movies, Series, Anime, Radar — and shelf-chips stays hidden on All.
  assert.deepEqual(node("shelf-groups").children.map((n) => n.textContent), ["All", "Movies", "Series", "Anime", "Radar"]);
  assert.equal(node("shelf-chips").hidden, true);
  assert.equal(node("browse-section-saved").dataset.hasReady, "true");
  assert.equal(node("browse-grid").children[0].dataset.radar, "ready");
  // Clicking the graduated movie opens Detail, silently dismisses with revision, clears the Saved dot,
  // and refreshes Saved when closing Detail.
  node("browse-grid").children[0].children[0].dispatch("click");
  await settle();
  assert.deepEqual(dismissed, [{ mode: "dismiss", media_id: MATRIX.id, revision: "rev-m1" }]);
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  assert.equal(node("radar-summary").textContent, "Likely match");
  const savedCallsBeforeClose = sent("/feed/saved_all").length;
  node("title-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 15));
  await settle();
  assert.equal(sent("/feed/saved_all").length, savedCallsBeforeClose + 1);
  // Selecting Radar reveals the secondary filter chips (All · Movies · Series · Anime) and dims waiting tiles.
  node("shelf-groups").children.at(-1).dispatch("click");
  await settle();
  assert.equal(node("shelf-chips").hidden, false);
  assert.deepEqual(node("shelf-chips").children.map((n) => n.textContent), ["All", "Movies", "Series", "Anime"]);
  assert.equal(node("browse-grid").children[0].dataset.radar, "waiting");
  node("shelf-chips").children[2].dispatch("click");
  await settle();
  assert.equal(sent("/feed/radar_tv").length, 1);
});

test("Release Radar treats Source found as an arrival and keeps an acknowledged Ready lit", async () => {
  const foundSummary = "Copy found on Premiumize · Choose Source to play";
  let radarItems = [
    { media_id: MATRIX.id, kind: "movie", title: MATRIX.title, mode: "copy", state: "found", confidence: "unknown", newly_ready: false, newly_found: true, arrived: true, revision: "rev-f1", summary: foundSummary },
    { media_id: GOT.id, kind: "series", title: GOT.title, mode: "season", season: 2, state: "found", confidence: "unknown", found: 10, total: 10, newly_ready: false, newly_found: true, arrived: true, revision: "rev-g2" },
  ];
  const dismissed = [];
  const { remote, connect, node } = profileFixture({
    "GET /api/v1/radar": () => [200, { items: structuredClone(radarItems) }],
    "POST /api/v1/radar": (body) => {
      dismissed.push(body);
      radarItems = radarItems.map((r) => (r.media_id === body.media_id ? { ...r, newly_ready: false, newly_found: false } : r));
      return [200, { items: structuredClone(radarItems) }];
    },
    "GET /api/v1/feed/saved_all": () => [200, { feed: "saved_all", page: 1, has_more: false, items: [{ ...MATRIX, saved: true }, { ...GOT, saved: true }] }],
  });
  const tile = (index) => node("browse-grid").children[index];
  const label = (index) => tile(index).children[0].children.at(-1).textContent;
  await connect(ALEX_AUDIENCE);
  remote.api.setMode("browse");
  remote.api.selectSection("saved", { force: true });
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, "true", "Source found lights the Saved dot");
  assert.equal(node("mode-browse").dataset.hasReady, "true");
  assert.deepEqual([tile(0).dataset.radar, label(0)], ["found", "Source found"]);
  assert.deepEqual([tile(1).dataset.radar, label(1)], ["found", "S2 Found"]);
  // The season is later verified and acknowledged elsewhere: Ready, never dimmed as Waiting.
  radarItems = radarItems.map((r) => (r.media_id === GOT.id ? { ...r, state: "ready", confidence: "confirmed", newly_found: false } : r));
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.deepEqual([tile(1).dataset.radar, label(1)], ["ready", "Confirmed"]);
  assert.equal(node("browse-section-saved").dataset.hasReady, "true");
  // Opening the found title acknowledges that milestone only.
  tile(0).children[0].dispatch("click");
  await settle();
  assert.deepEqual(dismissed, [{ mode: "dismiss", media_id: MATRIX.id, revision: "rev-f1", milestone: "found" }]);
  assert.equal(node("browse-section-saved").dataset.hasReady, undefined);
  assert.equal(node("title-radar").dataset.state, "found");
  assert.equal(node("radar-summary").textContent, "Source found");
  assert.equal(node("radar-status").textContent, foundSummary);
  assert.equal(node("radar-dismiss").hidden, true);
  assert.equal(tile(0).dataset.radar, "found", "an acknowledged found row keeps its state");
  // A later verified match arrives again as Ready on the same monitor revision.
  radarItems = radarItems.map((r) => (r.media_id === MATRIX.id ? { ...r, state: "ready", confidence: "confirmed", newly_ready: true } : r));
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("browse-section-saved").dataset.hasReady, "true");
  assert.deepEqual([tile(0).dataset.radar, label(0)], ["ready", "Newly Ready"]);
  assert.equal(node("radar-dismiss").hidden, false);
  assert.equal(node("radar-dismiss").textContent, "Dismiss from Newly Ready");
  // Stopping a previously acknowledged arrival clears the cached snapshot so
  // Stop hides and enrollment buttons reappear immediately.
  radarItems = [];
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("radar-stop").hidden, true);
  assert.equal(node("radar-copy").hidden, false);
});

test("Release Radar dismisses a Source found arrival optimistically from the title", async () => {
  let radarItems = [];
  let finish;
  const posted = [];
  const { remote, connect, node } = profileFixture({
    "GET /api/v1/radar": () => [200, { items: structuredClone(radarItems) }],
    "POST /api/v1/radar": (body) => {
      posted.push(body);
      radarItems = radarItems.map((r) => ({ ...r, newly_found: false }));
      return new Promise((resolve) => { finish = () => resolve([200, { items: structuredClone(radarItems) }]); });
    },
  });
  await connect(ALEX_AUDIENCE);
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  radarItems = [{ media_id: MATRIX.id, kind: "movie", title: MATRIX.title, mode: "copy", state: "found", confidence: "unknown", newly_ready: false, newly_found: true, revision: "rev-f1", summary: "" }];
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("mode-browse").dataset.hasReady, "true");
  assert.equal(node("radar-status").textContent, "Source found · Choose Source to play");
  assert.equal(node("radar-dismiss").hidden, false);
  assert.equal(node("radar-dismiss").textContent, "Dismiss this arrival");
  node("radar-dismiss").dispatch("click");
  await settle();
  assert.deepEqual(posted, [{ mode: "dismiss", media_id: MATRIX.id, kind: "movie", title: MATRIX.title, revision: "rev-f1", milestone: "found" }]);
  assert.equal(node("mode-browse").dataset.hasReady, undefined, "cleared before the reply");
  assert.equal(node("radar-dismiss").hidden, true);
  finish();
  await settle();
  assert.equal(node("mode-browse").dataset.hasReady, undefined);
  assert.equal(node("radar-summary").textContent, "Source found");
  assert.equal(node("radar-stop").hidden, false);
});

test("Release Radar shows household coverage and saves without monitoring when a copy is already available", async () => {
  const coverage = { tier: "detect", summary: "Premiumize can spot a cached copy. Other sources send a release reminder." };
  let available = true;
  const { remote, connect, node, sent } = profileFixture({
    "GET /api/v1/radar": () => [200, { items: [], coverage }],
    "POST /api/v1/radar": (body) => (available
      ? [200, { items: [], outcome: "already_available" }]
      : [200, { items: [{ ...body, state: "waiting", confidence: "unknown", newly_ready: false, revision: "rev-w1", summary: "Waiting for a copy" }] }]),
  });
  await connect(ALEX_AUDIENCE);
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  assert.equal(node("radar-coverage").hidden, false);
  assert.equal(node("radar-coverage").textContent, coverage.summary);
  assert.notEqual(node("title-saved").dataset.saved, "true");
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(node("title-saved").dataset.saved, "true");
  assert.equal(sent("/saved").length, 0, "Brain saved it with the Radar request");
  assert.equal(node("radar-summary").textContent, "Off");
  assert.equal(node("radar-status").textContent, "Already available · Saved");
  assert.equal(node("toast-text").textContent, "Already available · Saved");
  assert.equal(node("radar-copy").hidden, false);
  assert.equal(node("radar-stop").hidden, true);
  assert.equal(node("radar-coverage").textContent, coverage.summary, "a reply without coverage keeps the last one");
  // Once monitored, the row's own summary replaces the household note.
  available = false;
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(node("radar-summary").textContent, "Waiting");
  assert.equal(node("radar-status").textContent, "Waiting for a copy");
  assert.equal(node("radar-coverage").hidden, true);
});

test("Release Radar preserves a fresh enrollment when an older unsave reply arrives last", async () => {
  let finish;
  const { remote, node, connect } = profileFixture({
    "GET /api/v1/works/by-media/anime%3A123": () => [200, {
      ...RIVER_WORK, active_work_id: 11, item: { ...RIVER_WORK.item, saved: true },
    }],
    "GET /api/v1/radar": () => [200, { items: [RIVER_READY] }],
    "POST /api/v1/saved": () => new Promise((resolve) => {
      finish = () => resolve([200, { saved: false, canonical_key: "al:987" }]);
    }),
  });
  await connect(ALEX_AUDIENCE);
  remote.api.openTitle(remote.api.titleFromItem(RIVER));
  await settle();
  node("title-saved").dispatch("click");
  const changed = { type: "saved_changed", viewer_id: ALEX.id, canonical_key: "al:987" };
  remote.socket.receive({ ...changed, media_id: RIVER.id, saved: false });
  assert.equal(node("radar-summary").textContent, "Off");
  remote.socket.receive({ ...changed, media_id: "al:987", saved: true });
  remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
  await settle();
  assert.equal(node("radar-summary").textContent, "Confirmed");
  finish();
  await settle();
  assert.equal(node("title-saved-label").textContent, "Saved");
  assert.equal(node("radar-summary").textContent, "Confirmed");
  assert.equal(node("title-saved").disabled, false);
  assert.notEqual(node("toast-text").textContent, "Removed from Saved");
});

test("Release Radar reconciles an unsave across a reconnect that missed the Saved events", async () => {
  for (const reenrolled of [true, false]) {
    let finish;
    let items = [{ media_id: MATRIX.id, kind: "movie", mode: "copy", state: "waiting" }];
    const { remote, node, connect, setRoom } = profileFixture({
      "GET /api/v1/media/movie%3A603": () => [200, { ...MATRIX, saved: true }],
      "GET /api/v1/radar": () => [200, { items }],
      "POST /api/v1/saved": () => new Promise((resolve) => {
        finish = () => resolve([200, { saved: false, canonical_key: MATRIX.id }]);
      }),
    });
    await connect();
    remote.api.openTitle(remote.api.titleFromItem(MATRIX));
    await settle();
    node("title-saved").dispatch("click");
    remote.socket.listeners.get("close")();
    await remote.api.connect();
    remote.socket.listeners.get("open")();
    setRoom(null);
    await settle();
    // The reconnect saw either a new enrollment or the original one just
    // before Brain processed our request. The post-ack state decides.
    if (!reenrolled) items = [];
    finish();
    await settle();
    assert.equal(node("radar-summary").textContent, reenrolled ? "Waiting" : "Off");
    assert.equal(node("title-saved-label").textContent, reenrolled ? "Saved" : "Save");
  }
});

for (const order of ["Radar first", "Saved first", "ack first", "disconnected", "before room"]) {
  test(`Reconnect restores Saved after a missed enrollment (${order})`, async () => {
    let finish, releaseRadar, releaseSaved;
    let reconnect = false;
    const enrolled = { media_id: MATRIX.id, kind: "movie", mode: "copy", state: "ready", confidence: "confirmed" };
    const { remote, node, connect, setRoom, sent } = profileFixture({
      "GET /api/v1/media/movie%3A603": () => [200, { ...MATRIX, saved: true }],
      "GET /api/v1/radar": () => !reconnect || order === "Radar first" ? [200, { items: [enrolled] }]
        : new Promise((resolve) => { releaseRadar = () => resolve([200, { items: [enrolled] }]); }),
      "GET /api/v1/feed/saved_all": () => !reconnect || order === "Saved first" ? [200, { items: [MATRIX] }]
        : new Promise((resolve) => { releaseSaved = () => resolve([200, { items: [MATRIX] }]); }),
      "POST /api/v1/saved": () => new Promise((resolve) => {
        finish = () => resolve([200, { saved: false, canonical_key: MATRIX.id }]);
      }),
    });
    await connect();
    await remote.api.loadFeed("saved_all");
    remote.api.openTitle(remote.api.titleFromItem(MATRIX));
    await settle();
    node("title-saved").dispatch("click");
    remote.socket.receive({ type: "saved_changed", media_id: MATRIX.id, saved: false });
    assert.equal(node("browse-grid").children.length, 0);
    reconnect = true;
    remote.socket.listeners.get("close")();
    const deliver = async () => {
      finish();
      await settle();
      assert.notEqual(node("toast-text").textContent, "Removed from Saved");
    };
    if (order === "disconnected") await deliver();
    await remote.api.connect();
    remote.socket.listeners.get("open")();
    if (order === "before room") await deliver();
    setRoom(null);
    await settle();
    if (order !== "disconnected" && order !== "before room") await deliver();
    if (order.endsWith(" first") && order !== "ack first") assert.equal(node("title-saved-label").textContent, "Saved");
    assert.notEqual(node("toast-text").textContent, "Removed from Saved");
    reconnect = false;
    releaseSaved?.();
    releaseRadar?.();
    await settle();
    assert.equal(node("radar-summary").textContent, "Confirmed");
    assert.equal(node("title-saved-label").textContent, "Saved");
    assert.equal(node("browse-grid").children.length, 1);
    assert.notEqual(node("toast-text").textContent, "Removed from Saved");
    node("title-saved").dispatch("click");
    assert.equal(sent("/saved").at(-1).body.saved, false);
    finish();
    await settle();
  });
}

test("Saved ignores removed works in delayed first and appended pages while keeping siblings", async () => {
  for (const append of [false, true]) {
    let finish;
    const { remote, node, connect } = profileFixture({
      "GET /api/v1/feed/saved_all": (_body, calls) => append && calls.at(-1).path.endsWith("page=1")
        ? [200, { items: [MATRIX], has_more: true }]
        : new Promise((resolve) => { finish = () => resolve([200, { items: [RIVER, { ...RIVER, id: "al:986", work_id: 10 }] }]); }),
    });
    await connect();
    if (append) await remote.api.loadFeed("saved_all");
    const page = remote.api.loadFeed("saved_all", { append });
    remote.socket.receive({ type: "saved_changed", media_id: "work:11", canonical_key: "al:987", saved: false });
    finish();
    await page;
    assert.deepEqual([...node("browse-grid").children].map((n) => n.dataset.id), append ? [MATRIX.id, "al:986"] : ["al:986"]);
  }
});

test("Release Radar ignores superseded enrollment acknowledgements for the removed work only", async () => {
  for (const removed of ["same", "alias", "work", "sibling"]) {
    let finish;
    const { remote, connect, node, sent } = profileFixture({
      "GET /api/v1/works/by-media/anime%3A123": () => [200, { ...RIVER_WORK, active_work_id: 11 }],
      "POST /api/v1/radar": (body) => new Promise((resolve) => {
        finish = () => resolve([200, { items: [{ ...body, state: "waiting" }] }]);
      }),
    });
    await connect(ALEX_AUDIENCE);
    remote.api.openTitle(remote.api.titleFromItem(RIVER));
    await settle();
    node("radar-copy").dispatch("click");
    const change = { type: "saved_changed", viewer_id: ALEX.id, saved: false };
    if (removed === "same") {
      remote.socket.receive({ ...change, saved: true, media_id: "al:987", canonical_key: "show:123" });
      remote.socket.receive({ ...change, media_id: "al:987", canonical_key: "show:123" });
    } else if (removed === "alias") {
      remote.socket.receive({ ...change, media_id: "tv:123", canonical_key: "show:123" });
    } else if (removed === "work") {
      remote.socket.receive({ ...change, media_id: "work:11", canonical_key: "work:11" });
    } else {
      remote.socket.receive({ ...change, media_id: "al:986", work_id: 10 });
    }
    if (removed !== "sibling") remote.socket.receive({ type: "radar_changed", viewer_id: ALEX.id });
    finish();
    await settle();
    assert.equal(node("title-saved").dataset.saved, String(removed === "sibling"), removed);
    assert.equal(node("radar-summary").textContent, removed === "sibling" ? "Waiting" : "Off", removed);
    if (removed !== "sibling") assert.equal(sent("/radar").at(-1).method, "GET");
    assert.equal(node("title-saved").disabled, false);
  }
});

test("Release Radar never re-saves a removed movie on a late POST, with or without a Radar event", async () => {
  for (const notify of [false, true]) {
    let finish;
    const { connect, node, remote, sent } = profileFixture({
      "POST /api/v1/radar": (body) => new Promise((resolve) => {
        finish = () => resolve([200, { items: [{ ...body, state: "waiting" }] }]);
      }),
    });
    await connect();
    remote.api.openTitle(remote.api.titleFromItem(MATRIX));
    await settle();
    node("radar-copy").dispatch("click");
    const change = { type: "saved_changed", media_id: MATRIX.id, canonical_key: MATRIX.id };
    remote.socket.receive({ ...change, saved: true });
    if (notify) remote.socket.receive({ type: "radar_changed" });
    remote.socket.receive({ ...change, saved: false });
    assert.equal(node("title-saved-label").textContent, "Save");
    finish();
    await settle();
    assert.equal(node("title-saved-label").textContent, "Save");
    assert.equal(node("radar-summary").textContent, "Off");
    assert.deepEqual(sent("/radar").map((c) => c.method), ["GET", "POST", "GET"]);
  }
});

test("Release Radar sends the observed dismissal revision verbatim and reloads a conflict without dismissing its replacement", async () => {
  let row = { media_id: MATRIX.id, kind: MATRIX.kind, title: MATRIX.title, state: "ready", confidence: "confirmed", newly_ready: true, revision: " old/α+1= " };
  const { remote, connect, node, sent } = profileFixture({
    "GET /api/v1/radar": () => [200, { items: [structuredClone(row)] }],
    "POST /api/v1/radar": (body) => {
      if (body.revision !== row.revision) return [409, { error: "radar_changed" }];
      row.newly_ready = false;
      return [200, { items: [structuredClone(row)] }];
    },
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  row = { ...row, revision: "next", summary: "Newer release" };
  node("radar-dismiss").dispatch("click");
  await settle();
  const posts = () => sent("/radar").filter((c) => c.method === "POST");
  assert.equal(posts().length, 1);
  assert.equal(posts()[0].body.revision, " old/α+1= ");
  assert.equal(sent("/radar").at(-1).method, "GET");
  assert.match(node("radar-status").textContent, /Newer release/);
  assert.equal(node("radar-dismiss").hidden, false);
  assert.equal(node("radar-dismiss").disabled, false);
  node("radar-dismiss").dispatch("click");
  await settle();
  assert.equal(posts()[1].body.revision, "next");
  assert.equal(node("radar-dismiss").hidden, true);
});

test("Release Radar keeps failed writes retryable and old Brains free of inactive controls", async () => {
  const { remote, node, connect, sent } = profileFixture({
    "POST /api/v1/radar": () => [503, { error: "unavailable" }],
  });
  await connect();
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle();
  node("radar-copy").dispatch("click");
  await settle();
  assert.equal(node("radar-copy").disabled, false);
  assert.equal(node("title-saved").dataset.saved, "false");
  assert.equal(sent("/saved").length, 0);
  const older = watchRemote({}, { dom: true });
  older.remote.api.openTitle(older.remote.api.titleFromItem(MATRIX));
  await settle();
  assert.equal(older.remote.elementById("title-radar").hidden, true);
});

const episodeMeta = (row) => row.children[0].children[1].children.find((n) => n.className === "episode-meta")?.textContent ?? null;

test("an in-progress episode asks on the phone; watched and unwatched episodes play in one tap", async () => {
  const remote = await titleRemote({ "/api/v1/series/1399?inline_specials=1": GOT_DETAIL });
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  assert.equal(rows.length, 3);
  const sheet = remote.elementById("resume-sheet");

  rows[0].children[0].dispatch("click");
  assert.equal(sheet.open, false, "a watched episode starts over without asking");
  assert.deepEqual(plays(remote).at(-1), { type: "play_media", viewer_id: "household", target_device_id: "tv-1", media_id: "series:1399", season: 1, episode: 1, stream_id: null });

  rows[2].children[0].dispatch("click");
  assert.equal(sheet.open, false, "an unstarted episode plays at once");
  assert.equal(plays(remote).at(-1).episode, 3);
  assert.equal(plays(remote).length, 2);

  rows[1].children[0].dispatch("click");
  assert.equal(sheet.open, true);
  assert.equal(plays(remote).length, 2);
  assert.equal(remote.elementById("resume-context").textContent, "S01 · E02");
  assert.equal(remote.elementById("resume-heading").textContent, "The Kingsroad");
  assert.equal(remote.elementById("resume-continue-label").textContent, "Resume from 16:00");
  remote.elementById("resume-continue").dispatch("click");
  assert.deepEqual(plays(remote).at(-1), { type: "play_media", viewer_id: "household", target_device_id: "tv-1", media_id: "series:1399", season: 1, episode: 2, stream_id: null, start_secs: 960 });
  assert.equal(rows[1].dataset.sent, "true");
  await w3aSettle(750);
  assert.equal(remote.elementById("title-sheet").open, false);

  // Play on Title Detail resumes the brain's next up the same way.
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  remote.elementById("title-play").dispatch("click");
  assert.equal(sheet.open, true);
  remote.elementById("resume-restart").dispatch("click");
  assert.deepEqual(plays(remote).at(-1), { type: "play_media", viewer_id: "household", target_device_id: "tv-1", media_id: "series:1399", season: 1, episode: 2, stream_id: null, start_secs: 0 });

  // Choose Source from the in-progress episode row keeps the print and asks.
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  remote.elementById("episode-list").children[1].children[1].dispatch("click");
  await w3aSettle(40);
  remote.elementById("print-list").children[0].children[0].dispatch("click");
  assert.equal(sheet.open, true);
  assert.equal(remote.elementById("resume-context").textContent, "S01 · E02 · Chosen source");
  remote.elementById("resume-continue").dispatch("click");
  assert.deepEqual(plays(remote).at(-1), { type: "play_media", viewer_id: "household", target_device_id: "tv-1", media_id: "series:1399", season: 1, episode: 2, stream_id: "c1", start_secs: 960 });
});

test("closing Title Detail takes an open resume question with it, and returnToRemote closes it first", async () => {
  const progress = { position_secs: 862, duration_secs: 8160, percent: 10.5, watched: false };
  const remote = await titleRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress } });
  const { api } = remote;
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-play").dispatch("click");
  assert.equal(remote.elementById("resume-sheet").open, true);
  remote.elementById("title-sheet").close();
  await w3aSettle(10);
  assert.equal(remote.elementById("resume-sheet").open, false);
  remote.elementById("resume-continue").dispatch("click");
  assert.equal(plays(remote).length, 0, "a closed question can't send");

  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  remote.elementById("title-play").dispatch("click");
  api.returnToRemote();
  await w3aSettle(750);
  assert.equal(remote.elementById("resume-sheet").open, false);
  assert.equal(remote.elementById("title-sheet").open, false);
});

test("a percent-only bookmark estimates its playhead from the duration", async () => {
  const remote = await titleRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress: { percent: 50, watched: false } } });
  const { api } = remote;
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  // 136 min runtime, half watched: 68:00.
  assert.deepEqual(plain(api.resumePlanFor({ mediaId: "movie:603", kind: "movie" })), { resumeSecs: 4080, progressPct: 50 });
  remote.elementById("title-play").dispatch("click");
  assert.equal(remote.elementById("resume-continue-label").textContent, "Resume from 1:08:00");
});

test("episode rows show their own score, ★ 8.6, for series episodes and anime units, and nothing for none", async () => {
  const remote = await titleRemote({ "/api/v1/series/1399?inline_specials=1": GOT_DETAIL });
  const { api } = remote;
  const series = plain(api.episodeFromSeries(GOT_DETAIL.episodes[0], "series:1399"));
  assert.equal(series.rating, 8.6);
  assert.equal(api.episodeFromSeries({ ...GOT_DETAIL.episodes[0], rating: 0 }, "series:1399").rating, null);
  assert.equal(api.episodeFromSeries({ ...GOT_DETAIL.episodes[0], rating: 11 }, "series:1399").rating, null);
  assert.equal(api.episodeFromSeries({ ...GOT_DETAIL.episodes[0], rating: null }, "series:1399").rating, null);

  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  assert.equal(episodeMeta(rows[0]), "★ 8.6 · 1h 2m · Watched");
  assert.equal(episodeMeta(rows[1]), "★ 8.2 · 56m");
  assert.equal(episodeMeta(rows[2]), "58m", "a zero is no score at all");

  const [part] = plain(api.seasonPillsFromWork({ spine: [{ work_id: 7, media_id: "al:154587", label: "Season 1", title: "Frieren", entity_kind: "cour" }] }));
  const rated = api.episodeFromUnit({ unit: 3, title: "Killing Magic", runtime_mins: 24, rating: 8.6 }, part);
  const unrated = api.episodeFromUnit({ unit: 4, title: "The Land Where Souls Rest", runtime_mins: 24, rating: 0 }, part);
  const missing = api.episodeFromUnit({ unit: 5, title: "Phantoms of the Dead", runtime_mins: 24 }, part);
  assert.equal(rated.rating, 8.6);
  assert.equal(unrated.rating, null);
  assert.equal(missing.rating, null);
  api.openTitle(api.titleFromItem({ id: "al:154587", kind: "anime", title: "Frieren" }));
  api.appendEpisodes([rated, unrated, missing]);
  const units = remote.elementById("episode-list").children;
  assert.equal(episodeMeta(units[0]), "★ 8.6 · 24m");
  assert.equal(episodeMeta(units[1]), "24m");
  assert.equal(episodeMeta(units[2]), "24m");
});

/* ---------- Phone Remote: Watch Here pickers, full-screen controls, and Mark watched ---------- */

const AUDIO_TRACKS = [
  { index: 0, label: "English · AC-3 5.1", lang: "eng", codec: "ac3", channels: 6, is_default: true },
  { index: 1, label: "Italian · AC-3 5.1", lang: "ita", codec: "ac3", channels: 6 },
  { index: 2, lang: "jpn", codec: "aac", channels: 2 },
];
const PICKER_SUBS = [
  { id: 1, label: "English (Forced)", lang: "en", forced: true, vtt_url: "/api/v1/watch/s1/subs/1.vtt?c=cap", playlist_url: "/api/v1/watch/s1/subs/1.m3u8?c=cap" },
  { id: 2, label: "English", lang: "eng", vtt_url: "/api/v1/watch/s1/subs/2.vtt?c=cap", playlist_url: "/api/v1/watch/s1/subs/2.m3u8?c=cap" },
  { id: 3, label: "Español", lang: "spa", vtt_url: "/api/v1/watch/s1/subs/3.vtt?c=cap", playlist_url: "/api/v1/watch/s1/subs/3.m3u8?c=cap" },
];

/** A catch whose session carries audio tracks, late-night audio and the TV's subtitle language. */
function pickerRoutes({ session = {}, info = {} } = {}) {
  let current = { ...SESSION, audio_tracks: AUDIO_TRACKS, audio_index: 0, night_mix_available: true, night_mix: false, preferred_subtitle_lang: "eng", ...session };
  let version = 0;
  return catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: current }],
    "GET /api/v1/watch/s1": () => [200, { ...current, subtitles: PICKER_SUBS, ...info }],
    "POST /api/v1/watch/s1/audio": (body) => {
      version += 1;
      current = {
        ...current,
        url: `/api/v1/watch/s1/file?c=cap&v=${version}`,
        audio_index: Number.isInteger(body.audio_index) ? body.audio_index : current.audio_index,
        night_mix: typeof body.night === "boolean" ? body.night : current.night_mix,
      };
      return [200, current];
    },
  });
}

/** Watch here with the video primed (text tracks a test can read) before the catch. */
async function catchPicker(routes, options = {}, prime = () => {}) {
  const harness = watchRemote(routes, { dom: true, ...options });
  const { remote, video } = harness;
  // The tracks the app added, newest per id, each with the mode the app gave it.
  Object.defineProperty(video, "textTracks", {
    configurable: true,
    get: () => [...new Map(video.children.filter((n) => String(n.id || "").startsWith("watch-sub-")).map((n) => [n.id, n])).values()],
  });
  prime(harness);
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  await settle();
  return harness;
}

const optionLabel = (row) => row.children[0].children[0].textContent;
const optionTag = (row) => row.children[0].children[0].children[0]?.textContent ?? "";
const showing = (video) => video.textTracks.filter((t) => t.mode === "showing").map((t) => t.id);

test("the Audio chip opens a picker: every track, a seamless switch at the viewer's place, and Late-night audio explained", async () => {
  const { remote, video, sent } = await catchPicker(pickerRoutes());
  const sheet = remote.elementById("watch-audio-sheet");
  const chip = remote.elementById("watch-audio");
  assert.equal(remote.elementById("watch-audio-value").textContent, "English", "the chip names the track, never 'Night mix'");
  assert.equal(chip.getAttribute("aria-label"), "Audio: English. Late-night audio off");
  assert.equal(chip.getAttribute("aria-disabled"), "false");

  chip.dispatch("click");
  assert.equal(sheet.open, true);
  assert.equal(sent("/audio").length, 0, "opening the picker switches nothing");
  const rows = () => remote.elementById("watch-audio-tracks").children;
  assert.deepEqual(rows().map(optionLabel), ["English · AC-3 5.1", "Italian · AC-3 5.1", "Japanese · AAC Stereo"]);
  assert.deepEqual(rows().map((r) => r.getAttribute("aria-checked")), ["true", "false", "false"]);
  assert.equal(remote.elementById("watch-audio-tracks-section").hidden, false);
  assert.equal(remote.elementById("watch-night-section").hidden, false);
  assert.equal(remote.elementById("watch-night").getAttribute("aria-checked"), "false");

  // Picking a track: one POST at the title time, the sheet closes, the player reattaches.
  video.currentTime = 4400;
  rows()[1].dispatch("click", { stopPropagation() {} });
  assert.equal(sheet.open, false, "a track choice closes the sheet at once");
  await settle();
  assert.deepEqual(sent("/audio")[0].body, { audio_index: 1, position_secs: 4400 });
  assert.equal(remote.api.watchState.session.audio_index, 1);
  assert.equal(video.src, "http://127.0.0.1:7420/api/v1/watch/s1/file?c=cap&v=1");
  assert.equal(remote.api.watchState.pendingSeek !== null || video.currentTime === 4400, true, "reattached at the viewer's place");
  assert.equal(remote.elementById("toast-text").textContent, "Audio: Italian · AC-3 5.1");
  assert.equal(remote.elementById("watch-audio-value").textContent, "Italian");

  // Late-night audio: a plain-English switch that stays open and toggles live.
  chip.dispatch("click");
  assert.deepEqual(rows().map((r) => r.getAttribute("aria-checked")), ["false", "true", "false"]);
  remote.elementById("watch-night").dispatch("click", { stopPropagation() {} });
  await settle();
  assert.deepEqual(sent("/audio")[1].body.night, true);
  assert.equal(sheet.open, true, "the switch keeps the sheet up");
  assert.equal(remote.elementById("watch-night").getAttribute("aria-checked"), "true");
  assert.equal(remote.elementById("toast-text").textContent, "Late-night audio on");
  assert.equal(chip.getAttribute("aria-label"), "Audio: Italian. Late-night audio on");
  // Choosing the track already playing just closes the sheet.
  rows()[1].dispatch("click", { stopPropagation() {} });
  await settle();
  assert.equal(sent("/audio").length, 2);
  assert.equal(sheet.open, false);

  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  assert.match(html, /id="watch-night-label">Late-night audio</);
  assert.match(html, /Softens explosions and boosts voices for headphones or a sleeping house/);
  assert.doesNotMatch(html, /Night mix/);

  const { api } = remote;
  assert.equal(api.audioChipValue({ night_mix: true }), "Late-night", "no track list: the mix is the value");
  assert.equal(api.audioChipValue({ night_mix: false }), "Standard");
  assert.equal(api.audioChipValue({ audio_tracks: AUDIO_TRACKS, audio_index: 2 }), "Japanese");
  assert.equal(api.audioTrackLabel({ index: 3, codec: "truehd", channels: 8 }), "Track 4 · TrueHD 7.1");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("the Subtitles chip opens a picker: Off and every track, Forced tagged, and the TV's language picked once without overriding a hand choice", async () => {
  const { remote, video } = await catchPicker(pickerRoutes());
  const { api } = remote;
  const mountedTracks = () => video.children.filter((n) => String(n.id || "").startsWith("watch-sub-"));
  assert.equal(api.watchState.subId, 2, "the TV's English, the full track before the forced one");
  assert.deepEqual(showing(video), ["watch-sub-2"]);
  assert.equal(mountedTracks().length, 1, "at most one <track> is mounted so Chrome cannot show two English tracks at once");
  assert.equal(remote.elementById("watch-subs-value").textContent, "English");

  const sheet = remote.elementById("watch-subs-sheet");
  remote.elementById("watch-subs").dispatch("click");
  assert.equal(sheet.open, true, "a picker, not one-by-one cycling");
  const rows = () => remote.elementById("watch-subs-list").children;
  assert.deepEqual(rows().map(optionLabel), ["Off", "English (Forced)", "English", "Español"]);
  assert.deepEqual(rows().map(optionTag), ["", "(Forced)", "", ""]);
  assert.deepEqual(rows().map((r) => r.getAttribute("aria-checked")), ["false", "false", "true", "false"]);

  rows()[3].dispatch("click", { stopPropagation() {} });
  assert.equal(sheet.open, false);
  assert.equal(api.watchState.subId, 3);
  assert.deepEqual(showing(video), ["watch-sub-3"]);
  assert.equal(mountedTracks().length, 1, "switching replaces the single mounted <track>");
  assert.equal(remote.elementById("watch-subs-value").textContent, "Español");

  remote.elementById("watch-subs").dispatch("click");
  rows()[0].dispatch("click", { stopPropagation() {} });
  assert.equal(api.watchState.subId, -1);
  assert.deepEqual(showing(video), []);
  assert.equal(mountedTracks().length, 0, "Off unmounts every <track>");
  assert.equal(remote.elementById("watch-subs-value").textContent, "Off");

  // Another info refresh never undoes the viewer's Off.
  await api.refreshSessionInfo(api.watchState.session);
  assert.equal(api.watchState.subId, -1, "a hand choice outranks the TV's language");
  remote.elementById("watch-stop").dispatch("click");
  await settle();

  // Without a preference, or with nothing in that language, subtitles stay off.
  const none = await catchPicker(pickerRoutes({ session: { preferred_subtitle_lang: null } }));
  assert.equal(none.remote.api.watchState.subId, -1);
  none.remote.elementById("watch-stop").dispatch("click");
  await settle();
  const korean = await catchPicker(pickerRoutes({ session: { preferred_subtitle_lang: null }, info: { preferred_subtitle_lang: "kor" } }));
  assert.equal(korean.remote.api.watchState.subId, -1);
  korean.remote.elementById("watch-stop").dispatch("click");
  await settle();

  assert.equal(api.langKey("eng"), "en");
  assert.equal(api.langKey("en-US"), "en");
  assert.equal(api.langKey("English"), "en");
  assert.equal(api.langKey("jpn"), "ja");
  assert.equal(api.preferredSubtitle(PICKER_SUBS, "en").id, 2);
  assert.equal(api.preferredSubtitle(PICKER_SUBS.slice(0, 1), "eng").id, 1, "a forced track when it is the only match");
  assert.equal(api.preferredSubtitle(PICKER_SUBS, "spa").id, 3);
  assert.equal(api.preferredSubtitle(PICKER_SUBS, "fr"), null);
});

test("full screen: a tap shows or hides the controls instead of pausing, they fade while playing, and their Subtitles and Audio open the pickers in the stage", async () => {
  const hud = [];
  let exits = 0;
  const globals = {
    setTimeout(callback, ms) {
      if (ms === 3500) {
        hud.push(callback);
        return hud.length;
      }
      const timer = setTimeout(callback, ms);
      timer.unref?.();
      return timer;
    },
    clearTimeout(id) {
      if (typeof id === "number") hud[id - 1] = null;
      else clearTimeout(id);
    },
  };
  const runHud = () => hud.splice(0).forEach((cb) => cb?.());
  const { remote, video } = await catchPicker(pickerRoutes(), { navigator: PIXEL, globals }, ({ remote: r }) => {
    r.elementById("watch-stage").requestFullscreen = async () => {};
    r.sandbox.document.exitFullscreen = async () => { exits += 1; };
  });
  const stage = remote.elementById("watch-stage");
  const overlay = remote.elementById("watch-fs-overlay");
  const tap = (target = { closest: () => null }) => stage.dispatch("click", { target });

  remote.sandbox.document.fullscreenElement = stage;
  remote.documentDispatch("fullscreenchange");
  assert.equal(stage.dataset.fsHud, "true", "the controls show on the way in");
  assert.equal(overlay.getAttribute("aria-hidden"), "false");
  assert.equal(overlay.inert, false);
  assert.equal(remote.elementById("watch-fs-title").textContent, "Winter Is Coming");
  runHud();
  assert.equal(stage.dataset.fsHud, "false", "playing, they fade after 3.5 s");
  assert.equal(overlay.inert, true, "hidden controls take no focus");

  tap();
  assert.equal(stage.dataset.fsHud, "true");
  assert.equal(video.paused, false, "in full screen a tap reveals the controls, it never pauses");
  tap();
  assert.equal(stage.dataset.fsHud, "false");
  assert.equal(video.paused, false);

  // Paused from the controls: they stay up.
  tap();
  remote.elementById("watch-fs-play").dispatch("click", { stopPropagation() {} });
  assert.equal(video.paused, true);
  video.dispatch("pause");
  runHud();
  assert.equal(stage.dataset.fsHud, "true", "paused, the controls never fade");

  // The full-screen Subtitles and Audio buttons open the pickers, which live in the stage.
  remote.elementById("watch-fs-subs").dispatch("click", { stopPropagation() {} });
  assert.equal(remote.elementById("watch-subs-sheet").open, true);
  // A tap inside a picker is the picker's, never the stage's.
  tap({ closest: (sel) => (sel === "input, dialog" ? remote.elementById("watch-subs-sheet") : null) });
  assert.equal(stage.dataset.fsHud, "true");
  assert.equal(video.paused, true);
  remote.elementById("watch-subs-sheet").close();
  await settle();
  remote.elementById("watch-fs-audio").dispatch("click", { stopPropagation() {} });
  assert.equal(remote.elementById("watch-audio-sheet").open, true);
  assert.equal(remote.elementById("watch-audio-tracks").children.length, 3);

  // Playing with a picker open, the controls still stay up; closing it lets them fade.
  video.paused = false;
  video.dispatch("playing");
  runHud();
  assert.equal(stage.dataset.fsHud, "true", "an open picker keeps the controls up");
  remote.elementById("watch-audio-sheet").close();
  await sleep(5); // the dialog's close event fires on a later task
  runHud();
  assert.equal(stage.dataset.fsHud, "false");

  // The scrub and times follow the title.
  video.currentTime = 4500;
  video.dispatch("timeupdate");
  assert.equal(remote.elementById("watch-fs-pos").textContent, "1:15:00");
  assert.equal(remote.elementById("watch-fs-dur").textContent, "2:04:00");

  tap();
  remote.elementById("watch-fs-exit").dispatch("click", { stopPropagation() {} });
  assert.equal(exits, 1);
  remote.sandbox.document.fullscreenElement = null;
  remote.documentDispatch("fullscreenchange");
  assert.equal(stage.dataset.fsHud, "false");
  tap();
  assert.equal(video.paused, true, "outside full screen a tap pauses, as before");

  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.watch-fs-overlay \{[^}]*display: none;/);
  assert.match(css, /\.watch-stage:fullscreen\[data-fs-hud="true"\] \.watch-fs-overlay \{/);
  assert.match(css, /\.watch-stage:-webkit-full-screen\[data-fs-hud="true"\] \.watch-fs-overlay \{/);
  assert.match(css, /env\(safe-area-inset-top, 0px\)/);
  assert.match(css, /env\(safe-area-inset-left, 0px\)/);
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const stageHtml = html.slice(html.indexOf('id="watch-stage"'), html.indexOf('class="watch-body"'));
  for (const id of ["watch-fs-overlay", "watch-fs-scrub", "watch-fs-subs", "watch-fs-audio", "watch-fs-exit", "watch-audio-sheet", "watch-subs-sheet"]) {
    assert.ok(stageHtml.includes(`id="${id}"`), `${id} lives inside the stage`);
  }
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

/** A Title Detail brain that also records every Mark watched POST (and can refuse them). */
function watchedFetch(items, posts, { fail = () => false } = {}) {
  return (url, init = {}) => {
    const path = String(url).replace(/^https?:\/\/[^/]+/, "");
    if (init.method === "POST" && path === "/api/v1/watched") {
      const body = JSON.parse(init.body);
      posts.push(body);
      return fail(body) ? w3aJsonReply({ error: "nope" }, { status: 500 }) : w3aJsonReply({ ok: true, watched: body.watched, updated: 1 });
    }
    if (path === "/api/v1/streams/resolve") return w3aJsonReply({ candidates: printsCandidates, auto_play: { id: "c1" } });
    if (Object.hasOwn(items, path)) return w3aJsonReply(items[path]);
    return w3aJsonReply({});
  };
}

async function watchedRemote(items, options = {}) {
  const posts = [];
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: watchedFetch(items, posts, options) });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [TV] });
  await w3aSettle(10);
  return { remote, posts };
}

const hasProgressBar = (node) => node.children.some((n) => n.className === "tile-progress");

test("Mark watched on a film: beside Choose Source, it toggles, posts scope title, and drops the progress bar", async () => {
  const progress = { position_secs: 862, duration_secs: 8160, percent: 10.5, watched: false };
  let refuse = false;
  const { remote, posts } = await watchedRemote({ "/api/v1/media/movie%3A603": { ...MATRIX, progress } }, { fail: () => refuse });
  const { api } = remote;
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  const button = remote.elementById("title-watched");
  const label = remote.elementById("title-watched-label");
  assert.equal(button.hidden, false);
  assert.equal(label.textContent, "Mark watched");
  assert.ok(hasProgressBar(remote.elementById("title-poster")), "part-way through shows on the poster");

  button.dispatch("click");
  assert.equal(label.textContent, "Watched ✓", "at once, before the brain answers");
  assert.equal(button.dataset.watched, "true");
  assert.equal(hasProgressBar(remote.elementById("title-poster")), false);
  await w3aSettle(10);
  assert.deepEqual(posts[0], { media_id: "movie:603", kind: "movie", title: "The Matrix", watched: true, scope: "title" });
  assert.equal(remote.elementById("toast-text").textContent, "Marked as watched");
  // A watched film plays from the start in one tap.
  remote.elementById("title-play").dispatch("click");
  assert.equal(remote.elementById("resume-sheet").open, false);
  assert.equal(plays(remote).length, 1);

  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  api.openTitle({ ...api.titleFromItem(MATRIX), watched: true });
  assert.equal(label.textContent, "Watched ✓");
  button.dispatch("click");
  await w3aSettle(10);
  assert.deepEqual(posts[1], { media_id: "movie:603", kind: "movie", title: "The Matrix", watched: false, scope: "title" });
  assert.equal(label.textContent, "Mark watched");
  assert.equal(remote.elementById("toast-text").textContent, "Marked unwatched");

  // A refused update puts the button back and says so.
  refuse = true;
  button.dispatch("click");
  assert.equal(label.textContent, "Watched ✓");
  await w3aSettle(10);
  assert.equal(label.textContent, "Mark watched");
  assert.equal(remote.elementById("toast-text").textContent, "Couldn’t update watched");
  refuse = false;

  // Another screen finishing it updates the open sheet.
  remote.socket.receive({ type: "progress_updated", progress: { media_id: "movie:603", kind: "movie", position_secs: 8100, duration_secs: 8160, percent: 99, watched: true } });
  assert.equal(label.textContent, "Watched ✓");

  // Series mark by episode and season instead.
  api.openTitle(api.titleFromItem(GOT));
  assert.equal(button.hidden, true);
});

test("Mark watched on episodes and seasons: a quiet check per aired row, a season action, scope episode and season, and rows that follow", async () => {
  const { remote, posts } = await watchedRemote({ "/api/v1/series/1399?inline_specials=1": GOT_DETAIL });
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  const check = (i) => rows[i].children[2];
  const season = remote.elementById("season-watched");
  assert.equal(rows.length, 3);
  assert.deepEqual([0, 1, 2].map((i) => check(i).className), Array(3).fill("icon-button quiet episode-watched"));
  assert.deepEqual([0, 1, 2].map((i) => check(i).dataset.watched), ["true", "false", "false"]);
  assert.equal(check(0).getAttribute("aria-label"), "Mark E01 unwatched");
  assert.equal(check(2).getAttribute("aria-label"), "Mark E03 watched");
  assert.equal(season.hidden, false);
  assert.equal(season.textContent, "Mark season watched");

  check(2).dispatch("click");
  assert.equal(rows[2].dataset.watched, "true", "the row follows at once");
  assert.equal(episodeMeta(rows[2]), "58m · Watched");
  assert.equal(check(2).getAttribute("aria-label"), "Mark E03 unwatched");
  await w3aSettle(10);
  assert.deepEqual(posts[0], { media_id: "series:1399", kind: "series", title: "Game of Thrones", watched: true, scope: "episode", season: 1, episode: 3 });

  // The part-watched episode loses its progress bar, and the season is now all watched.
  assert.ok(hasProgressBar(rows[1].children[0].children[1]));
  check(1).dispatch("click");
  assert.equal(hasProgressBar(rows[1].children[0].children[1]), false);
  assert.equal(season.textContent, "Mark season unwatched");
  assert.equal(remote.elementById("season-pills").children[0].dataset.watched, "true", "the pill shows the season is done");
  await w3aSettle(10);

  season.dispatch("click");
  assert.deepEqual([0, 1, 2].map((i) => rows[i].dataset.watched), [undefined, undefined, undefined]);
  assert.deepEqual([0, 1, 2].map((i) => episodeMeta(rows[i])), ["★\u00A08.6 · 1h 2m", "★\u00A08.2 · 56m", "58m"]);
  assert.equal(season.textContent, "Mark season watched");
  assert.equal(remote.elementById("season-pills").children[0].dataset.watched, undefined);
  await w3aSettle(10);
  assert.deepEqual(posts.at(-1), {
    media_id: "series:1399", kind: "series", title: "Game of Thrones", watched: false, scope: "season", season: 1,
    episodes: [
      { season: 1, episode: 1, title: "Winter Is Coming" },
      { season: 1, episode: 2, title: "The Kingsroad" },
      { season: 1, episode: 3, title: "Lord Snow" },
    ],
  });
  season.dispatch("click");
  assert.deepEqual([0, 1, 2].map((i) => check(i).dataset.watched), ["true", "true", "true"]);
  await w3aSettle(10);
  assert.equal(posts.at(-1).watched, true);
  assert.equal(remote.elementById("toast-text").textContent, "Season 1 marked as watched");

  // The TV (or another phone) moving an episode updates its row while the sheet is open.
  remote.socket.receive({ type: "watch_progress", progress: { media_id: "series:1399", kind: "series", season: 1, episode: 2, position_secs: 600, duration_secs: 3360, percent: 17.9, watched: false } });
  assert.equal(check(1).dataset.watched, "false");
  assert.ok(hasProgressBar(rows[1].children[0].children[1]));
  assert.equal(season.textContent, "Mark season watched");

  // An episode that hasn't aired has nothing to mark.
  api.appendEpisodes([api.episodeFromSeries({ season: 1, episode: 4, title: "Cripples", air_date: "2999-01-01" }, "series:1399")]);
  assert.equal(rows[3].children.length, 2);
});

test("Marking watched draws the check in: only on the user's own mark, cancelled by unmark, staggered across a season", async () => {
  const { remote } = await watchedRemote({ "/api/v1/series/1399?inline_specials=1": GOT_DETAIL });
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  const runs = [];
  const icons = [0, 1, 2].map((i) => {
    const icon = rows[i].children[2].querySelector(".icon");
    icon.cancels = 0;
    icon.animate = (frames, opts) => runs.push({ row: i, frames, opts });
    icon.getAnimations = () => [{ cancel: () => { icon.cancels += 1; } }];
    return icon;
  });
  assert.equal(runs.length, 0, "opening the sheet draws nothing");

  rows[2].children[2].dispatch("click");
  assert.equal(runs.length, 1);
  assert.deepEqual(Array.from(runs[0].frames, (f) => f.strokeDashoffset), [24, 0]);
  assert.equal(runs[0].opts.delay, 0);
  assert.ok(runs[0].opts.duration <= 300, "UI motion stays under 300ms");
  await w3aSettle(10);

  // Unmarking cancels any draw in flight and animates nothing.
  const cancelsBefore = icons[2].cancels;
  rows[2].children[2].dispatch("click");
  assert.equal(runs.length, 1);
  assert.equal(icons[2].cancels, cancelsBefore + 1);
  await w3aSettle(10);

  // A season mark cascades over only the rows that flip (E01 was already watched).
  runs.length = 0;
  remote.elementById("season-watched").dispatch("click");
  assert.deepEqual(runs.map((r) => [r.row, r.opts.delay]), [[1, 0], [2, 30]]);
  await w3aSettle(10);

  // Keyboard use never waits on motion.
  runs.length = 0;
  remote.sandbox.document.documentElement.dataset.input = "key";
  rows[0].children[2].dispatch("click");
  rows[0].children[2].dispatch("click");
  assert.equal(runs.length, 0);
  delete remote.sandbox.document.documentElement.dataset.input;
  await w3aSettle(10);
});

/** Stubs WAAPI on each episode row's check icon, recording draws and cancels. */
function recordCheckDraws(rows) {
  const runs = [];
  const icons = [...rows].map((row, i) => {
    const icon = row.children[2].querySelector(".icon");
    icon.cancels = 0;
    icon.animate = (_frames, opts) => runs.push({ row: i, delay: opts.delay });
    icon.getAnimations = () => [{ cancel: () => { icon.cancels += 1; } }];
    return icon;
  });
  return { runs, icons };
}

test("watched rollbacks settle without drawing: a refused unmark, a refused season mark, and an authoritative unmark mid-draw", async () => {
  let refuse = false;
  const { remote } = await watchedRemote({ "/api/v1/series/1399?inline_specials=1": GOT_DETAIL }, { fail: () => refuse });
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  const check = (i) => rows[i].children[2];
  const state = () => [0, 1, 2].map((i) => check(i).dataset.watched);
  const { runs, icons } = recordCheckDraws(rows);

  // A refused unmark puts the check back quietly, never as a fresh confirmation.
  refuse = true;
  check(0).dispatch("click");
  assert.equal(check(0).dataset.watched, "false");
  await w3aSettle(10);
  assert.equal(check(0).dataset.watched, "true");
  assert.equal(remote.elementById("toast-text").textContent, "Couldn’t update watched");
  assert.equal(runs.length, 0, "a rollback never draws");
  assert.ok(icons[0].cancels > 0, "the restored check is settled");

  // A refused season mark draws the two rows it flipped, then settles them back and replays nothing.
  remote.elementById("season-watched").dispatch("click");
  assert.deepEqual(runs.map((r) => r.row), [1, 2]);
  const cancels = icons.map((icon) => icon.cancels);
  await w3aSettle(10);
  assert.deepEqual(state(), ["true", "false", "false"]);
  assert.equal(runs.length, 2, "E01 was never unwatched, so nothing replays for it or the others");
  assert.ok(icons[1].cancels > cancels[1] && icons[2].cancels > cancels[2], "the in-flight draws stop");
  refuse = false;

  // The TV unmarking an episode mid-draw cancels it.
  check(2).dispatch("click");
  assert.equal(runs.length, 3);
  await w3aSettle(10);
  const before = icons[2].cancels;
  remote.socket.receive({ type: "watch_progress", progress: { media_id: "series:1399", kind: "series", season: 1, episode: 3, position_secs: 0, duration_secs: 3480, percent: 0, watched: false } });
  assert.equal(check(2).dataset.watched, "false");
  assert.ok(icons[2].cancels > before);
  assert.equal(runs.length, 3);
});

test("the film's check draws on mark, survives its own echo, and settles on a refused unmark or another title", async () => {
  let refuse = false;
  const { remote } = await watchedRemote({ "/api/v1/media/movie%3A603": { ...MATRIX }, "/api/v1/series/1399?inline_specials=1": GOT_DETAIL }, { fail: () => refuse });
  const { api } = remote;
  api.openTitle(api.titleFromItem(MATRIX));
  await w3aSettle(20);
  const button = remote.elementById("title-watched");
  const icon = button.querySelector(".icon");
  let runs = 0;
  icon.cancels = 0;
  icon.animate = () => { runs += 1; };
  icon.getAnimations = () => [{ cancel: () => { icon.cancels += 1; } }];

  button.dispatch("click");
  assert.equal(runs, 1);
  const drawn = icon.cancels;
  remote.socket.receive({ type: "progress_updated", progress: { media_id: "movie:603", kind: "movie", position_secs: 8100, duration_secs: 8160, percent: 99, watched: true } });
  assert.equal(icon.cancels, drawn, "the film's own watched echo leaves the draw alone");
  await w3aSettle(10);

  refuse = true;
  button.dispatch("click");
  await w3aSettle(10);
  assert.equal(button.dataset.watched, "true");
  assert.equal(remote.elementById("toast-text").textContent, "Couldn’t update watched");
  assert.equal(runs, 1, "the refused unmark restores the check without drawing it");
  refuse = false;

  button.dispatch("click");
  await w3aSettle(10);
  button.dispatch("click");
  assert.equal(runs, 2);
  const marked = icon.cancels;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(20);
  assert.ok(icon.cancels > marked, "a different title cancels the draw");
});

test("a long season mark indexes rows once and draws only a few checks on screen", async () => {
  const episodes = Array.from({ length: 200 }, (_, i) => ({ season: 1, episode: i + 1, title: `Episode ${i + 1}`, overview: "", runtime_mins: 50 }));
  const { remote } = await watchedRemote({ "/api/v1/series/1399?inline_specials=1": { ...GOT_DETAIL, seasons: [{ season_number: 1, episode_count: 200 }], next_up: null, episodes } });
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const list = remote.elementById("episode-list");
  assert.equal(list.children.length, 200);
  const { runs } = recordCheckDraws(list.children);
  // Rows 0-4 scrolled above, 5-20 on screen, the rest below the fold.
  remote.sandbox.window.innerHeight = 800;
  list.children.forEach((row, i) => {
    const top = i < 5 ? -200 : i <= 20 ? 40 * (i - 5) : 900;
    row.children[2].getBoundingClientRect = () => ({ top, bottom: top + 44 });
  });
  let kids = list.children;
  let reads = 0;
  Object.defineProperty(list, "children", { configurable: true, get() { reads += 1; return kids; }, set(value) { kids = value; } });

  remote.elementById("season-watched").dispatch("click");
  assert.ok(reads <= 3, `the list is indexed once, not scanned per episode (read ${reads} times)`);
  assert.deepEqual(runs.map((r) => [r.row, r.delay]), [5, 6, 7, 8, 9, 10, 11, 12].map((row, i) => [row, i * 30]));
  assert.ok(kids.every((row) => row.children[2].dataset.watched === "true"), "every row still marks");
  await w3aSettle(10);
});

function seasonEchoRemote() {
  const twoSeasons = { ...GOT_DETAIL, seasons: [{ season_number: 1, episode_count: 4 }, { season_number: 2, episode_count: 3 }] };
  const unwatched = { position_secs: 0, duration_secs: 3600, percent: 0, watched: false };
  const seasonOne = { episodes: GOT_DETAIL.episodes.map((ep) => ({ ...ep, progress: unwatched })) };
  return watchedRemote({ "/api/v1/series/1399?inline_specials=1": twoSeasons, "/api/v1/series/1399/season/1?inline_specials=1": seasonOne });
}

const echoSeason = (remote, extra) => remote.socket.receive({ type: "watched_changed", media_id: "series:1399", scope: "season", ...extra });

test("the phone's own season echo leaves settled rows alone: selection, loaded pages, keyboard focus and the cascade survive", async () => {
  const { remote } = await seasonEchoRemote();
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const list = remote.elementById("episode-list");
  const seasonButton = remote.elementById("season-watched");
  // A later page of episodes, loaded on top of the first.
  api.appendEpisodes([api.episodeFromSeries({ season: 1, episode: 4, title: "Cripples, Bastards, and Broken Things" }, "series:1399")]);
  assert.equal(list.children.length, 4);
  const rows = [...list.children];
  const same = () => list.children.length === rows.length && rows.every((row, i) => list.children[i] === row);
  rows[2].children[0].dispatch("click"); // selects E03 (and sends it to the TV)
  assert.equal(rows[2].dataset.selected, "true");
  await w3aSettle(10);
  const { runs, icons } = recordCheckDraws(rows);

  // A keyboard user on E02's check marks the season; the brain echoes it back.
  const root = remote.sandbox.document.documentElement;
  root.dataset.input = "key";
  rows[1].children[2].focus();
  seasonButton.dispatch("click");
  delete root.dataset.input;
  echoSeason(remote, { season: 1, watched: true, updated: 3 });
  await w3aSettle(20);
  assert.ok(same(), "no rebuild: the same rows, page two included");
  assert.equal(rows[2].dataset.selected, "true", "the selection stays");
  assert.equal(remote.sandbox.document.activeElement, rows[1].children[2], "keyboard focus stays on the check");
  assert.deepEqual(rows.map((row) => row.children[2].dataset.watched), ["true", "true", "true", "true"]);

  // Its unmark echo is settled too.
  seasonButton.dispatch("click");
  await w3aSettle(10);
  echoSeason(remote, { season: 1, watched: false, updated: 4 });
  await w3aSettle(10);
  assert.ok(same(), "the unmark echo leaves the rows alone");

  // A pointer mark's cascade is not cut short by its own echo.
  runs.length = 0;
  seasonButton.dispatch("click");
  const cancels = icons.map((icon) => icon.cancels);
  echoSeason(remote, { season: 1, watched: true, updated: 4 });
  await w3aSettle(20);
  assert.equal(runs.length, 4);
  assert.deepEqual(icons.map((icon) => icon.cancels), cancels, "the echo cancels no draw");
  assert.ok(same());
});

test("a season watched_changed for another season leaves the open one alone; one the rows disagree with reloads", async () => {
  const { remote } = await seasonEchoRemote();
  const { api } = remote;
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  const list = remote.elementById("episode-list");
  const first = list.children[0];

  echoSeason(remote, { season: 2, watched: true, updated: 3 });
  await w3aSettle(20);
  assert.equal(list.children[0], first, "season 2 changing elsewhere doesn't touch season 1's rows");

  // Another phone unmarking season 1 disagrees with E01's check, so the rows reload from the brain.
  echoSeason(remote, { season: 1, watched: false, updated: 3 });
  await w3aSettle(20);
  assert.notEqual(list.children[0], first, "a real outside change reloads");
  assert.deepEqual(list.children.map((row) => row.children[2].dataset.watched), ["false", "false", "false"]);

  // An event without a watched flag can't be compared, so it reloads as before.
  const reloaded = list.children[0];
  echoSeason(remote, {});
  await w3aSettle(20);
  assert.notEqual(list.children[0], reloaded);
});

test("Mark watched on an anime part posts the part's media id and work id, by episode and by season", async () => {
  const FRIEREN = { id: "al:154587", kind: "anime", title: "Frieren" };
  const work = {
    item: FRIEREN,
    spine: [{ work_id: 7, media_id: "al:154587", label: "Season 1", title: "Frieren", entity_kind: "cour", episode_count: 2 }],
    active_work_id: 7,
    units: [{ unit: 1, title: "The Journey's End", runtime_mins: 24 }, { unit: 2, title: "It Didn't Have to Be Magic", runtime_mins: 24 }],
    total_units: 2,
  };
  const { remote, posts } = await watchedRemote({ "/api/v1/works/by-media/al%3A154587?inline_specials=1&split_specials=1": work });
  const { api } = remote;
  api.openTitle(api.titleFromItem(FRIEREN));
  await w3aSettle(30);
  const rows = remote.elementById("episode-list").children;
  assert.equal(rows.length, 2);
  assert.equal(remote.elementById("title-watched").hidden, true);
  rows[0].children[2].dispatch("click");
  await w3aSettle(10);
  assert.deepEqual(posts[0], { media_id: "al:154587", kind: "anime", title: "Frieren", watched: true, scope: "episode", season: 1, episode: 1, work_id: 7 });
  remote.elementById("season-watched").dispatch("click");
  await w3aSettle(10);
  assert.deepEqual(posts[1], {
    media_id: "al:154587", kind: "anime", title: "Frieren", watched: true, scope: "season", season: 1,
    episodes: [{ season: 1, episode: 1, title: "The Journey's End" }, { season: 1, episode: 2, title: "It Didn't Have to Be Magic" }],
    work_id: 7,
  });
  assert.equal(remote.elementById("season-watched").textContent, "Mark season unwatched");
});

test("Anime specials have a pill of their own, and play as the part that hosts them", async () => {
  const BEBOP = { id: "al:1", kind: "anime", title: "Cowboy Bebop" };
  const flags = "inline_specials=1&split_specials=1";
  const movie = { work_id: 7, unit: 1, unit_kind: "special", title: "The Movie", runtime_mins: 115 };
  // Owned episodes have gaps, so a page can't be counted by its last number.
  const units = [{ work_id: 7, unit: 1, title: "Asteroid Blues" }, movie, { work_id: 7, unit: 60, title: "Late" }];
  const work = {
    item: BEBOP, work_id: 7, active_work_id: 7,
    spine: [
      { work_id: 7, media_id: "al:1", label: "Season 1", title: "Cowboy Bebop", entity_kind: "cour", episode_count: 3 },
      { work_id: 8, media_id: "al:5", label: "Champion Road", title: "Champion Road", entity_kind: "special", episode_count: 1 },
    ],
    units, total_units: 4, specials_count: 2,
    next_up: { work_id: 7, unit_kind: "special", unit: 1, season: 0, title: "The Movie", is_resume: true, resume_secs: 900 },
  };
  const { remote, posts } = await watchedRemote({
    [`/api/v1/works/by-media/al%3A1?${flags}`]: work,
    [`/api/v1/works/7/units?${flags}&from=4&limit=50`]: { units: [{ work_id: 7, unit: 61, title: "Last" }], total: 4 },
    [`/api/v1/works/8/units?${flags}&from=1&limit=50`]: { units: [{ work_id: 8, unit: 1, unit_kind: "special", title: "Champion Road" }], total: 1 },
    "/api/v1/works/7/units?scope=specials&from=1&limit=50": { units: [movie, { work_id: 9, unit: 2, unit_kind: "special", title: "Trailer" }], total: 2 },
  });
  const { api } = remote;
  const list = remote.elementById("episode-list");
  const pills = () => remote.elementById("season-pills").children;
  const mark = async (row) => {
    list.children[row].children[2].dispatch("click");
    await w3aSettle(10);
    const { media_id, work_id, season, episode } = posts.at(-1);
    return [media_id, work_id, season, episode];
  };
  api.openTitle(api.titleFromItem(BEBOP));
  await w3aSettle(30);
  assert.deepEqual(pills().map((p) => p.textContent), ["Season 1", "Champion Road", "Specials"]);
  assert.match(remote.elementById("title-play-label").textContent, /^Resume.* · SP01$/);
  assert.equal(list.children.length, 3);
  assert.deepEqual(await mark(1), ["al:1", 7, 0, 1]);
  // The season leaves the special between its episodes alone.
  remote.elementById("season-watched").dispatch("click");
  await w3aSettle(10);
  assert.deepEqual(posts.at(-1).season, 1);
  const more = remote.elementById("episodes-more");
  assert.equal(more.hidden, false);
  more.onclick();
  await w3aSettle(10);
  assert.equal(list.children.length, 4);
  assert.equal(more.hidden, true);

  pills()[1].dispatch("click");
  await w3aSettle(10);
  assert.deepEqual(await mark(0), ["al:5", 8, 1, 1]);

  pills()[2].dispatch("click");
  await w3aSettle(10);
  assert.equal(list.children.length, 2);
  assert.equal(remote.elementById("season-watched").hidden, true);
  assert.deepEqual(await mark(0), ["al:1", 7, 0, 1]);
  assert.deepEqual(await mark(1), ["work:9", 9, 0, 2]);
});

const SPECIALS_FLAGS = "inline_specials=1&split_specials=1";
/** Part 7 has S01E01 to S01E02 and a placed S00E02. S00E01 is in the Specials list only. */
function specialsWork(extra = {}) {
  const units = [
    { work_id: 7, unit: 1, unit_kind: "episode", title: "Asteroid Blues" },
    { work_id: 7, unit: 2, unit_kind: "special", title: "The Movie" },
    { work_id: 7, unit: 2, unit_kind: "episode", title: "Stray Dog Strut" },
  ];
  return {
    item: { id: "al:1", kind: "anime", title: "Cowboy Bebop" }, work_id: 7, active_work_id: 7,
    spine: [{ work_id: 7, media_id: "al:1", label: "Season 1", title: "Cowboy Bebop", entity_kind: "cour", episode_count: 2 }],
    units, total_units: 3, specials_count: 3, ...extra,
  };
}
async function specialsRemote(work) {
  const requests = [];
  const specials = [
    { work_id: 7, unit: 1, unit_kind: "special", title: "Trailer" },
    { work_id: 7, unit: 2, unit_kind: "special", title: "The Movie" },
    { work_id: 7, unit: 10001, unit_kind: "special", title: "Other show" },
  ];
  const { remote } = await watchedRemote({
    [`/api/v1/works/by-media/al%3A1?${SPECIALS_FLAGS}`]: work,
    [`/api/v1/works/7?${SPECIALS_FLAGS}`]: work,
    get "/api/v1/works/7/units?scope=specials&from=1&limit=50"() {
      requests.push("specials");
      return { units: specials, total: 3 };
    },
  });
  const view = () => remote.api.detailView();
  return {
    remote, requests,
    label: () => remote.elementById("title-play-label").textContent,
    tags: () => remote.elementById("episode-list").children
      .map((row) => row.children[1].getAttribute("aria-label").replace("Choose source for ", "")),
    selected: () => view().selectedKey,
    pill: () => remote.elementById("season-pills").children.find((p) => p.getAttribute("aria-checked") === "true")?.textContent,
    open: async (hint) => {
      remote.api.openTitle(remote.api.titleFromItem(work.item), hint);
      await w3aSettle(30);
    },
  };
}

test("An anime with specials and nothing up next still lists its episodes", async () => {
  // Everything is watched, so the brain sends no next_up.
  const page = await specialsRemote(specialsWork());
  await page.open();
  assert.equal(page.pill(), "Season 1");
  assert.deepEqual([...page.tags()], ["E01", "SP02", "E02"]);
  assert.equal(page.remote.elementById("episodes-status").textContent, "");
});

test("A link to S00E01 opens the special and a link to S01E01 the episode", async () => {
  const nextUp = { work_id: 7, unit_kind: "episode", unit: 1, title: "Episode 1", is_resume: true, resume_secs: 600 };
  for (const next_up of [nextUp, { ...nextUp, unit_kind: "special", season: 0 }, undefined]) {
    const page = await specialsRemote(specialsWork({ next_up }));
    for (const ids of [{ media_id: "al:1" }, { work_id: 7 }]) {
      const hinted = `${JSON.stringify(ids)} ${next_up?.season}`;
      // Nothing places it between the episodes.
      await page.open({ ...ids, season: 0, episode: 1 });
      assert.equal(page.pill(), "Specials", hinted);
      assert.equal(page.selected(), "w7s1", hinted);
      assert.match(page.label(), next_up?.season === 0 ? /^Resume.* · SP01$/ : /^Play.* · SP01$/, hinted);

      // This one is in the season's own list.
      await page.open({ ...ids, season: 0, episode: 2 });
      assert.equal(page.pill(), "Season 1", hinted);
      assert.equal(page.selected(), "w7s2", hinted);
      assert.match(page.label(), /^Play.* · SP02$/, hinted);

      await page.open({ ...ids, season: 1, episode: 1 });
      assert.equal(page.pill(), "Season 1", hinted);
      assert.equal(page.selected(), "w7u1", hinted);
      assert.match(page.label(), next_up && next_up.season !== 0 ? /^Resume.* · E01$/ : /^Play.* · E01$/, hinted);
    }
  }
});

test("A watched season leaves the open Specials list alone, and a special of another show reads SP01", async () => {
  const page = await specialsRemote(specialsWork());
  await page.open({ media_id: "al:1", season: 0, episode: 1 });
  assert.deepEqual([...page.tags()], ["SP01", "SP02", "SP01"]);
  const loads = page.requests.length;
  const event = { type: "watched_changed", media_id: "al:1", work_id: 7, scope: "season", watched: true };
  for (const season of [1, undefined]) {
    page.remote.socket.receive({ ...event, season });
    await w3aSettle(20);
    assert.equal(page.requests.length, loads, `season ${season}`);
  }
  page.remote.socket.receive({ ...event, season: 0 });
  await w3aSettle(20);
  assert.equal(page.requests.length, loads + 1);
});

test("Issue #76: Direct Play Here works with zero TVs online, switches Choose Source target, and reveals Send to TV when a TV wakes", async () => {
  const directSession = {
    sid: "s-direct",
    playback_id: "p-direct",
    lane: "direct",
    url: "/api/v1/watch/s-direct/file?c=cap&v=0",
    title: "The Matrix",
    media_id: "movie:603",
    start_secs: 0,
    duration_secs: 8160,
    truth: "Same print",
    from_device: null,
    from_name: null,
    audience: { kind: "everyone" },
    subtitles: [],
    audio_tracks: [],
  };
  const routes = catchRoutes({
    "GET /api/v1/media/movie%3A603": () => [200, MATRIX],
    "POST /api/v1/watch": () => [200, directSession],
    "GET /api/v1/watch/s-direct": () => [200, directSession],
    "POST /api/v1/watch/s-direct/claim": (body) => [200, { playback_id: "p-direct", epoch: 1, owner_name: "Phone", position_secs: body.position_secs }],
    "POST /api/v1/watch/s-direct/release": () => [200, { ok: true, lease: null }],
    "POST /api/v1/streams/resolve": () => [200, {
      auto_play: { id: "c-browser", raw_title: "The.Matrix.1999.1080p.WEB-DL.AAC.mp4", cached: true, parsed: { resolution: 1080, hdr: "SDR", audio: "AAC", channels: "2.0" } },
      candidates: [{ id: "c-browser", raw_title: "The.Matrix.1999.1080p.WEB-DL.AAC.mp4", cached: true, parsed: { resolution: 1080, hdr: "SDR", audio: "AAC", channels: "2.0" } }],
    }],
  });
  const { remote, video, sent } = watchRemote(routes, { dom: true });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [] });
  await settle();

  remote.api.setMode("browse");
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle(20);
  const titlePlay = remote.elementById("title-play");
  assert.equal(titlePlay.getAttribute("aria-disabled"), null, "Play stays enabled with zero TVs online");
  assert.equal(remote.elementById("title-play-label").textContent, "Play on this phone");
  assert.equal(remote.elementById("title-watch-here").hidden, true, "no duplicate Watch here button when primary already plays here");

  // Choose Source with zero TVs ranks using ScreenCaps (device_id: null).
  remote.elementById("title-sources").dispatch("click");
  await settle(20);
  const resolveReq = sent("/api/v1/streams/resolve").at(-1);
  assert.equal(resolveReq.body.device_id, null);
  assert.equal(resolveReq.body.screen?.device_class, "browser");
  remote.elementById("prints-sheet").close();

  // Direct Play Here posts POST /api/v1/watch, closes Title Detail, switches to player, and hides Send to TV.
  titlePlay.dispatch("click");
  await settle(20);
  const [watchReq] = sent("/api/v1/watch");
  assert.equal(watchReq.body.media.media_id, "movie:603");
  assert.equal(watchReq.body.screen.device_class, "browser");
  assert.ok(watchReq.body.idempotency_key);
  assert.equal(remote.elementById("title-sheet").open, false);
  assert.equal(remote.elementById("watch").hidden, false);
  assert.equal(remote.elementById("watch-send").hidden, true, "Send to TV stays hidden when zero TVs are online");

  // First frame claims lease WITHOUT showing the Catch Undo toast.
  video.dispatch("loadedmetadata");
  video.dispatch("playing");
  await settle(10);
  assert.equal(sent("/claim").length, 1);
  assert.notEqual(remote.elementById("toast-text").textContent, "Moved to this phone");

  // When a TV wakes up mid-session, Send to TV appears live.
  remote.socket.receive({ type: "device_list", devices: [TV] });
  await settle(10);
  assert.equal(remote.elementById("watch-send").hidden, false);
  assert.equal(remote.elementById("watch-send-label").textContent, "Send to Living Room");

  // playhead_moved with matching prev_playback_id pauses even if media_id spelling differs.
  remote.socket.receive({ type: "playhead_moved", media_id: "tv:603", playback_id: "p-tv", prev_playback_id: "p-direct", owner_name: "Living Room" });
  assert.equal(remote.api.watchState.claimed, false);
  assert.equal(video.paused, true);

  remote.elementById("watch-stop").dispatch("click");
  await settle(10);
});

test("Issue #75: Android Chrome avoids sourceless play() and cold load(), sets Event duration, and updates MediaSession playbackState", async () => {
  let playCalls = 0;
  let loadCalls = 0;
  const mse = fakeMse();
  const REMUX = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=0",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    offset_secs: 4355,
    duration_secs: 8160,
  };
  const playlist = '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n#EXTINF:2.0,\nev/1/0.m4s\n';
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX }],
    "GET /api/v1/watch/s1": () => [200, REMUX],
    "GET /api/v1/watch/s1/index.m3u8": () => [200, playlist],
    "GET /api/v1/watch/s1/ev/1/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/1/0.m4s": () => [200, "seg0"],
  });
  const mediaSession = { playbackState: "none", metadata: null, setActionHandler() {} };
  const { remote, video } = watchRemote(routes, {
    globals: {
      MediaSource: mse.MediaSource,
      URL: mse.URL,
      navigator: { ...PIXEL, vibrate() {}, mediaSession },
    },
  });
  const origPlay = video.play.bind(video);
  video.play = () => { playCalls += 1; return origPlay(); };
  video.load = () => { loadCalls += 1; };

  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  assert.equal(playCalls, 0, "Android Chrome must NOT call play() on an empty <video> during tap");
  await settle();
  assert.equal(loadCalls, 0, "cold attach must NOT call load() on an unattached <video>");
  assert.equal(playCalls, 0, "MSE attach must NOT call play() before sourceopen + init + first segment");

  mse.sources[0].open();
  await sleep(30);
  assert.equal(mse.sources[0].duration, 8160 - 4355, "Event lane sets MediaSource duration so Chrome treats audio as long-form");
  assert.equal(playCalls, 1, "exactly one play() after init + first segment append");

  video.dispatch("playing");
  assert.equal(mediaSession.playbackState, "playing");
  video.paused = true;
  video.dispatch("pause");
  assert.equal(mediaSession.playbackState, "paused");

  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(mediaSession.playbackState, "none");
});

test("Stage 1 review fixes: Stop during pending Watch start releases orphan SID and never reopens player", async () => {
  let resolveWatch;
  const released = [];
  const routes = catchRoutes({
    "GET /api/v1/media/movie%3A603": () => [200, MATRIX],
    "POST /api/v1/watch": () => new Promise((resolve) => {
      resolveWatch = () => resolve([200, { ...SESSION, sid: "orphan-sid", from_device: null, from_name: null }]);
    }),
    "POST /api/v1/watch/orphan-sid/release": () => {
      released.push("orphan-sid");
      return [200, { ok: true }];
    },
  });
  const { remote } = watchRemote(routes, { dom: true });
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [] });
  await settle();

  remote.api.setMode("browse");
  remote.api.openTitle(remote.api.titleFromItem(MATRIX));
  await settle(20);
  remote.elementById("title-play").dispatch("click");
  await settle();
  assert.equal(remote.elementById("watch").hidden, false, "opening state visible");

  // User taps Stop BEFORE POST /api/v1/watch responds.
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(remote.elementById("watch").hidden, true);

  // Delayed POST /api/v1/watch finally resolves.
  resolveWatch();
  await settle();
  assert.equal(remote.elementById("watch").hidden, true, "cancelled start must NOT reopen player");
  assert.deepEqual(released, ["orphan-sid"], "orphaned session must be released");
});

test("Stage 1 review fixes: init-only Event playlist does not autoplay before media appends, and duration retries", async () => {
  let playCalls = 0;
  let durationAttempts = 0;
  let serveSeg = false;
  const mse = fakeMse();
  const REMUX = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=0",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    start_secs: 100,
    offset_secs: 100,
    duration_secs: 7200,
  };
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX }],
    "GET /api/v1/watch/s1": () => [200, REMUX],
    "GET /api/v1/watch/s1/index.m3u8": () => [
      200,
      serveSeg
        ? '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n#EXTINF:2.0,\nev/1/0.m4s\n'
        : '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n',
    ],
    "GET /api/v1/watch/s1/ev/1/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/1/0.m4s": () => [200, "seg0"],
  });
  const { remote, video } = watchRemote(routes, {
    globals: {
      MediaSource: mse.MediaSource,
      URL: mse.URL,
      navigator: { ...PIXEL, vibrate() {} },
    },
  });
  const origPlay = video.play.bind(video);
  video.play = () => { playCalls += 1; return origPlay(); };

  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();

  const src = mse.sources[0];
  let durVal = NaN;
  Object.defineProperty(src, "duration", {
    get() { return durVal; },
    set(v) {
      durationAttempts += 1;
      if (durationAttempts === 1) throw new Error("updating");
      durVal = v;
    },
  });

  src.open();
  await sleep(40);
  assert.equal(playCalls, 0, "init-only Event playlist must NOT call video.play() with no buffered media");

  serveSeg = true;
  await sleep(600);
  assert.equal(playCalls, 1, "play() fires once the first media segment appends");
  assert.equal(durVal, 7100, "MediaSource.duration retries after initial assignment throws");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Stage 1 review fixes: overlapping /resume and /audio serialize to latest revision", async () => {
  let resolveResume;
  const order = [];
  const REMUX_V1 = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=1",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    start_secs: 100,
    offset_secs: 100,
    duration_secs: 7200,
    night_mix_available: true,
    night_mix: false,
  };
  const REMUX_V2 = { ...REMUX_V1, url: "/api/v1/watch/s1/index.m3u8?c=cap&v=2", start_secs: 50, offset_secs: 50 };
  const REMUX_V3 = { ...REMUX_V2, url: "/api/v1/watch/s1/index.m3u8?c=cap&v=3", night_mix: true };
  const mse = fakeMse();
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX_V1 }],
    "GET /api/v1/watch/s1": () => [200, REMUX_V1],
    "POST /api/v1/watch/s1/resume": () => {
      order.push("resume");
      return new Promise((resolve) => {
        resolveResume = () => resolve([200, REMUX_V2]);
      });
    },
    "POST /api/v1/watch/s1/audio": (body) => {
      order.push(`audio@${body.position_secs}`);
      return [200, REMUX_V3];
    },
    "GET /api/v1/watch/s1/index.m3u8": () => [200, '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/3/init.mp4"\n#EXTINF:2.0,\nev/3/0.m4s\n'],
    "GET /api/v1/watch/s1/ev/3/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/3/0.m4s": () => [200, "seg0"],
  });
  const { remote, video, sent } = watchRemote(routes, {
    globals: {
      MediaSource: mse.MediaSource,
      URL: mse.URL,
      navigator: { ...PIXEL, vibrate() {} },
    },
  });

  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  mse.sources.at(-1).open();
  await sleep(30);

  // Trigger a seek outside Event window (/resume) AND toggle Late-night audio (/audio) before /resume resolves.
  const scrub = remote.elementById("watch-scrub");
  scrub.value = "50";
  scrub.dispatch("change");
  await settle();
  remote.elementById("watch-audio").dispatch("click");
  remote.elementById("watch-night").dispatch("click");
  await settle();
  assert.deepEqual(order, ["resume"], "/audio waits behind in-flight /resume");

  resolveResume();
  await sleep(40);
  mse.sources.at(-1).open();
  await sleep(40);
  assert.deepEqual(order, ["resume", "audio@50"], "/audio runs after /resume at the resumed seek position");
  assert.ok(sent("index.m3u8").some((r) => r.path.includes("v=3")), "player attaches latest v=3 revision");
  assert.equal(video.paused, false, "playing -> seek -> Late-night preserves play intent");
  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Stage 1 review fixes: two seeks during in-flight /resume attach cleanly to the final revision", async () => {
  const resolvers = [];
  const positions = [];
  const REMUX_V1 = {
    ...SESSION,
    lane: "remux",
    playlist: "event",
    url: "/api/v1/watch/s1/index.m3u8?c=cap&v=1",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    start_secs: 200,
    offset_secs: 200,
    duration_secs: 7200,
  };
  const mse = fakeMse();
  let rev = 1;
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: REMUX_V1 }],
    "GET /api/v1/watch/s1": () => [200, REMUX_V1],
    "POST /api/v1/watch/s1/resume": (body) => {
      positions.push(body.position_secs);
      const nextRev = ++rev;
      return new Promise((resolve) => {
        resolvers.push(() => resolve([200, {
          ...REMUX_V1,
          url: `/api/v1/watch/s1/index.m3u8?c=cap&v=${nextRev}`,
          start_secs: body.position_secs,
          offset_secs: body.position_secs,
        }]));
      });
    },
    "GET /api/v1/watch/s1/index.m3u8": () => [200, '#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="ev/1/init.mp4"\n#EXTINF:2.0,\nev/1/0.m4s\n'],
    "GET /api/v1/watch/s1/ev/1/init.mp4": () => [200, "init"],
    "GET /api/v1/watch/s1/ev/1/0.m4s": () => [200, "seg0"],
  });
  const { remote, video, sent } = watchRemote(routes, {
    globals: {
      MediaSource: mse.MediaSource,
      URL: mse.URL,
      navigator: { ...PIXEL, vibrate() {} },
    },
  });

  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  mse.sources.at(-1).open();
  await sleep(30);
  assert.equal(video.paused, false);

  // Two rapid seeks while the first /resume is still in flight.
  const scrub = remote.elementById("watch-scrub");
  scrub.value = "80";
  scrub.dispatch("change");
  await settle();
  scrub.value = "20";
  scrub.dispatch("change");
  await settle();
  assert.deepEqual(positions, [80], "second seek waits behind first /resume");

  resolvers.shift()();
  await sleep(20);
  assert.deepEqual(positions, [80, 20], "second /resume fires after first finishes");

  resolvers.shift()();
  await sleep(20);
  mse.sources.at(-1).open();
  await sleep(30);
  assert.ok(sent("index.m3u8").some((r) => r.path.includes("v=3")), "attaches to final v=3 revision");
  assert.equal(video.paused, false, "player resumes playing instead of stranding paused");

  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("Stage 2 (#77): brand, motion, desktop theater stage, and PR #70 pull-to-refresh CSS locks", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");

  // Brand lock: Velvet v3 Nap x Oxblood (5-dye Swatch Book + Quiet Champagne focus ring, zero retired v1/iris).
  assert.match(css, /--canvas:\s*#0a0908;/i);
  assert.match(css, /--dye-with:\s*#5c1420;/i);
  assert.match(css, /--lamp:\s*#e9dabb;/i);
  assert.match(css, /--focus-ring:\s*var\(--lamp\);/i);
  for (const dyeHex of ["#5c1420", "#245940", "#8f5614", "#8a321c", "#1a5263"]) {
    assert.ok(css.toLowerCase().includes(dyeHex), `missing v3 swatch dye ${dyeHex} in styles.css`);
  }
  assert.ok(!/#48101a|#7b1e2e|#8f88e8|#8b7cff|#06050c/i.test(css), "no retired iris or v1 oxblood regression in styles.css");
  assert.ok(html.includes("wordmark-svg"), "wordmark-svg present in index.html");
  assert.ok(html.includes('id="idle-browse"'), "idle-browse CTA present inside now-idle");
  assert.ok(html.includes("fonts/plus-jakarta-sans-regular.woff2"), "Plus Jakarta Sans preloaded in index.html");
  assert.ok(!html.includes("newsreader-regular.woff2"), "retired Newsreader preload removed from index.html");

  // Emil motion discipline: zero filter: brightness(), consolidated reduced-motion, keyboard-never-animates.
  assert.ok(!/filter:\s*brightness\(/i.test(css), "no filter: brightness() hovers");
  assert.equal((css.match(/@media\s*\(prefers-reduced-motion:\s*reduce\)/g) || []).length, 1, "single consolidated prefers-reduced-motion block");
  assert.match(css, /html\[data-input="key"\]/, "keyboard-never-animates invariant present");

  // Desktop Watch Here Cinema Instrument replaces the old 560px postage stamp and scales above 1240px.
  assert.match(css, /\.app\[data-here="true"\] \.watch\s*\{\s*width:\s*min\(100%,\s*clamp\(632px,\s*calc\(\(100dvh/);
  assert.match(css, /#watch-rotate\s*\{\s*display:\s*none;\s*\}/);

  // PR #70 pull-to-refresh rules survive verbatim.
  assert.match(css, /html\s*\{[^}]*overscroll-behavior-x:\s*none;\s*overscroll-behavior-y:\s*auto;/);
  assert.match(css, /html:has\(\.app\[data-here="true"\]\)\s*\{\s*overscroll-behavior-y:\s*none;\s*\}/);
});

test("Stage 2 (#77): Escape honors open dialog over rotated player, / works in Browse, and Watch Here HUD responds to m", async () => {
  const { remote, video } = await caught();
  const { sandbox, documentDispatch } = remote;

  // 1. Open dialog takes Escape priority over rotated player.
  const roots = new Set();
  const classList = { toggle: (name, on) => (on ? roots.add(name) : roots.delete(name)) };
  sandbox.document.documentElement = { classList, dataset: {} };
  sandbox.document.body = { classList };
  remote.elementById("watch-rotate").dispatch("click");
  assert.equal(remote.elementById("watch").dataset.rotate, "90");

  sandbox.document.querySelector = (sel) => (sel === "dialog[open]" ? { open: true } : null);
  let prevented = false;
  documentDispatch("keydown", { key: "Escape", preventDefault() { prevented = true; } });
  assert.equal(prevented, false, "Escape yields to open modal dialog");
  assert.equal(remote.elementById("watch").dataset.rotate, "90", "rotation stays intact while dialog owns Escape");

  // Closing the dialog restores Escape-to-upright.
  sandbox.document.querySelector = () => null;
  documentDispatch("keydown", { key: "Escape", preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(remote.elementById("watch").dataset.rotate, "0");

  // 2. Fullscreen HUD reveals on keyboard `m`.
  const stage = remote.elementById("watch-stage");
  sandbox.document.fullscreenElement = stage;
  stage.dataset.fsHud = "false";
  video.paused = false;
  let mPrevented = false;
  documentDispatch("keydown", { key: "m", preventDefault() { mPrevented = true; } });
  assert.equal(mPrevented, true, "m reveals fullscreen HUD");
  assert.equal(stage.dataset.fsHud, "true");
  sandbox.document.fullscreenElement = null;

  // 3. Stop Watch Here, switch to Browse, and verify `/` opens Search.
  remote.elementById("watch-stop").dispatch("click");
  await settle();
  remote.api.setMode("browse");
  assert.equal(remote.elementById("browse").hidden, false);
  remote.elementById("search-input").select = () => {};
  const searchSheet = remote.elementById("search-sheet");
  searchSheet.showModal = () => { searchSheet.open = true; };
  let slashPrevented = false;
  documentDispatch("keydown", { key: "/", preventDefault() { slashPrevented = true; } });
  assert.equal(slashPrevented, true, "/ shortcut opens search in Browse mode");
  assert.equal(searchSheet.open, true);
});

test("Stage 2 (#77): Audio and Subtitles pickers support WCAG 2.2 arrow-key focus without auto-selecting", async () => {
  let audioPostCount = 0;
  const routes = pickerRoutes();
  const baseAudio = routes["POST /api/v1/watch/s1/audio"];
  routes["POST /api/v1/watch/s1/audio"] = (...args) => {
    audioPostCount++;
    return baseAudio ? baseAudio(...args) : [200, SESSION];
  };
  const { remote } = await catchPicker(routes);
  try {
    // Wire querySelectorAll on the mock radiogroup containers so radioKeys can traverse radios.
    const tracks = remote.elementById("watch-audio-tracks");
    tracks.querySelectorAll = () => tracks.children;
    const subs = remote.elementById("watch-subs-list");
    subs.querySelectorAll = () => subs.children;

    // Open Audio picker and press ArrowDown: moves focus without mutating selection or posting.
    remote.elementById("watch-audio").dispatch("click");
    const items = tracks.children;
    assert.ok(items.length >= 2, "audio picker renders tracks");
    items[0].focus();
    let arrowPrevented = false;
    tracks.dispatch("keydown", { key: "ArrowDown", target: items[0], preventDefault() { arrowPrevented = true; } });
    assert.equal(arrowPrevented, true);
    assert.equal(remote.sandbox.document.activeElement, items[1], "ArrowDown moves focus to next track");
    assert.equal(audioPostCount, 0, "arrow navigation does not auto-select or trigger /audio POST");

    // Open Subtitles picker and verify ArrowDown moves focus from Off -> next option.
    remote.elementById("watch-subs").dispatch("click");
    assert.ok(subs.children.length >= 2, "subtitles picker renders options");
    subs.children[0].focus();
    let subPrevented = false;
    subs.dispatch("keydown", { key: "ArrowDown", target: subs.children[0], preventDefault() { subPrevented = true; } });
    assert.equal(subPrevented, true);
    assert.equal(remote.sandbox.document.activeElement, subs.children[1], "ArrowDown moves focus in Subtitles picker");
  } finally {
    remote.elementById("watch-stop").dispatch("click");
    await settle();
  }
});

test("opt-in Wrestling: hidden with zero discovery calls while off, a fourth Browse section once on", async () => {
  const calls = [];
  let flag = { enabled: false, rev: 0 };
  const WRESTLING_CATS = {
    categories: [
      { id: "wrestling_this_week", label: "This Week", group: "this_week", section: "wrestling" },
      { id: "wrestling_promotion_wwe", label: "WWE", group: "promotion", section: "wrestling" },
      { id: "wrestling_weekly", label: "Weekly Shows", group: "show", section: "wrestling" },
      { id: "wrestling_events", label: "All Events", group: "event", section: "wrestling" },
    ],
  };
  const fetchImpl = async (url, init = {}) => {
    const u = new URL(url, "http://127.0.0.1:7420");
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ method, url: u.pathname + u.search, body });
    if (u.pathname === "/api/v1/wrestling/settings") {
      if (method === "POST") flag = { enabled: body.enabled, rev: flag.rev + 1 };
      return jsonReply(200, flag);
    }
    if (u.pathname === "/api/v1/discovery") {
      return jsonReply(200, { categories: [{ id: "trending_movies", label: "Trending", group: "trending", section: "movies" }] });
    }
    if (u.pathname === "/api/v1/anime/discovery") return jsonReply(200, { categories: [] });
    if (u.pathname === "/api/v1/wrestling/discovery") return jsonReply(flag.enabled ? 200 : 404, flag.enabled ? WRESTLING_CATS : { code: "NOT_FOUND" });
    if (u.pathname.startsWith("/api/v1/feed/")) return jsonReply(200, { items: [], has_more: false });
    if (u.pathname === "/api/v1/home") return jsonReply(200, { rails: [] });
    return jsonReply(404, {});
  };
  const remote = loadRemoteHelpers({ fetchImpl });
  const { api } = remote;
  const discoveryCalls = () => calls.filter((c) => c.url.startsWith("/api/v1/wrestling/discovery"));
  const radio = remote.elementById("browse-section-wrestling");

  // The shipped markup hides Wrestling; the single-row segmented control adapts cleanly between 4 and 5 visible sections without hardcoded column offsets.
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  assert.match(html, /<button type="button" role="radio" aria-checked="false" tabindex="-1" data-section="wrestling" id="browse-section-wrestling" hidden>Wrestling<\/button>/);
  assert.match(html, /<section class="setup-library" id="setup-library"[^>]*hidden>/);
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.segmented \{[^}]*display: flex;[^}]*flex-wrap: nowrap;/);
  assert.match(css, /\.segmented::before \{[^}]*width: var\(--thumb-w\);[^}]*height: var\(--thumb-h\);/);
  assert.doesNotMatch(css, /\.segmented::before \{[^}]*bottom:\s*4px;/, "thumb must match only the active button's height, never stretch across the container");
  assert.match(css, /\.segmented:has\(> #browse-section-wrestling:not\(\[hidden\]\)\) \[role="radio"\] \{[^}]*font-size: 13\.5px;/);
  assert.match(css, /\.segmented:not\(\[data-thumb-measured="true"\]\)::before \{ display: none; \}/);
  assert.match(css, /\.segmented:not\(\[data-thumb-measured="true"\]\) \[role="radio"\]\[aria-checked="true"\] \{/);

  // Off: hidden before and after the brain answers, and Browse never asks for Wrestling.
  assert.equal(radio.hidden, true);
  await api.loadWrestling();
  assert.deepEqual({ ...api.wrestlingView() }, { enabled: false, rev: 0, known: true });
  assert.equal(radio.hidden, true);
  assert.equal(remote.elementById("setup-library").hidden, false, "the opt-in row shows once the brain answers");
  assert.equal(remote.elementById("setup-wrestling").getAttribute("aria-checked"), "false");
  api.setMode("browse");
  await settle(20);
  assert.equal(api.browseView().loaded, true);
  assert.deepEqual([...api.browseView().sections], ["movies"]);
  api.selectSection("wrestling");
  assert.equal(api.browseView().section, "movies", "an off section can't be selected");
  assert.equal(discoveryCalls().length, 0, calls.map((c) => c.url).join("\n"));

  // Turned on from Setup: the brain stores it, the radio appears and the shelves load.
  await api.setWrestlingEnabled(true);
  await settle(20);
  const post = calls.find((c) => c.method === "POST" && c.url === "/api/v1/wrestling/settings");
  assert.deepEqual({ ...post.body }, { enabled: true });
  assert.equal(radio.hidden, false);
  assert.equal(remote.elementById("setup-wrestling").getAttribute("aria-checked"), "true");
  assert.equal(discoveryCalls().length, 1);
  assert.ok(api.browseView().sections.includes("wrestling"));
  api.selectSection("wrestling");
  await settle(20);
  assert.equal(api.browseView().section, "wrestling");
  assert.ok(calls.some((c) => c.url.startsWith("/api/v1/feed/wrestling_this_week")), calls.map((c) => c.url).join("\n"));
  const groups = api.shelfGroupsFor("wrestling", WRESTLING_CATS.categories).map((g) => g.key);
  assert.deepEqual([...groups], ["trending", "promotion", "show", "event"]);

  // Another screen turns it off: hidden at once, Browse falls back to Movies, Wrestling shelves dropped.
  await api.connect();
  remote.socket.receive({ type: "wrestling_prefs", enabled: false, rev: 2 });
  assert.equal(radio.hidden, true);
  assert.equal(api.browseView().section, "movies");
  assert.ok(!api.browseView().sections.includes("wrestling"));
  // An older broadcast never undoes it.
  remote.socket.receive({ type: "wrestling_prefs", enabled: true, rev: 1 });
  assert.equal(radio.hidden, true);
  assert.equal(api.wrestlingView().enabled, false);
  await settle(20);
  assert.equal(discoveryCalls().length, 1, "no Wrestling discovery while off");
});

test("scrollable flex-column sheet bodies never shrink direct children to 0px when content overflows", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.sheet-body > \* \{\s*flex-shrink: 0;\s*\}/);
});

test("MSE feeder caches pending bytes on QuotaExceededError without re-fetching, never evicts the current GOP, and preserves stall watchdog", async (t) => {
  const playlist = [
    "#EXTM3U",
    "#EXT-X-VERSION:7",
    "#EXT-X-PLAYLIST-TYPE:VOD",
    "#EXT-X-TARGETDURATION:10",
    '#EXT-X-MAP:URI="init.mp4?c=cap&v=1"',
    "#EXTINF:10.0,",
    "seg/0.m4s?c=cap&v=1",
    "#EXTINF:10.0,",
    "seg/1.m4s?c=cap&v=1",
    "#EXTINF:10.0,",
    "seg/2.m4s?c=cap&v=1",
    "#EXT-X-ENDLIST",
  ].join("\n");

  let seg1Fetches = 0;
  let quotaActive = true;
  let removedRanges = [];
  let activities = 0;
  let bufferedRanges = [[0, 10]];

  const video = {
    currentTime: 6,
    paused: false,
    seeking: false,
    readyState: 4,
    src: "",
    get buffered() {
      return {
        length: bufferedRanges.length,
        start: (i) => bufferedRanges[i][0],
        end: (i) => bufferedRanges[i][1],
      };
    },
  };

  class FakeSourceBuffer extends EventTarget {
    constructor() {
      super();
      this.mode = "segments";
      this.updating = false;
    }
    get buffered() { return video.buffered; }
    remove(start, end) {
      removedRanges.push([start, end]);
      this.updating = true;
      queueMicrotask(() => {
        this.updating = false;
        this.dispatchEvent(new Event("updateend"));
      });
    }
    appendBuffer(bytes) {
      const label = new TextDecoder().decode(bytes);
      if (label === "seg1" && quotaActive) {
        const err = new Error("quota");
        err.name = "QuotaExceededError";
        throw err;
      }
      if (label === "seg1") bufferedRanges = [[0, 20]];
      if (label === "seg2") bufferedRanges = [[0, 30]];
      this.updating = true;
      queueMicrotask(() => {
        this.updating = false;
        this.dispatchEvent(new Event("updateend"));
      });
    }
  }

  class FakeMediaSource extends EventTarget {
    constructor() {
      super();
      this.readyState = "open";
      this.duration = NaN;
      setTimeout(() => this.dispatchEvent(new Event("sourceopen")), 0);
    }
    addSourceBuffer() { return new FakeSourceBuffer(); }
    endOfStream() { this.readyState = "ended"; }
  }

  const { remote } = watchRemote(
    {
      "GET /api/v1/watch/s1/index.m3u8": () => [200, playlist],
      "GET /api/v1/watch/s1/init.mp4": () => [200, "init"],
      "GET /api/v1/watch/s1/seg/0.m4s": () => [200, "seg0"],
      "GET /api/v1/watch/s1/seg/1.m4s": () => {
        seg1Fetches += 1;
        return [200, "seg1"];
      },
      "GET /api/v1/watch/s1/seg/2.m4s": () => [200, "seg2"],
    },
    {
      navigator: PIXEL,
      globals: {
        MediaSource: FakeMediaSource,
        URL: Object.assign(URL, { createObjectURL: () => "blob:fake", revokeObjectURL: () => {} }),
      },
    },
  );

  const feeder = remote.api.createFeeder(video, {
    src: "http://127.0.0.1:7420/api/v1/watch/s1/index.m3u8?c=cap&v=1",
    mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"',
    vod: true,
    startAt: 0,
    wantsPlay: () => true,
    pendingSeek: () => null,
    onBuffered: () => {},
    onReady: () => {},
    onActivity: () => { activities += 1; },
    onFatal: () => { throw new Error("unexpected fatal"); },
    onOutside: () => {},
  });
  t.after(() => feeder.destroy());

  const tick = (ms = 25) => new Promise((r) => setTimeout(r, ms));
  await tick();
  const activitiesAfterQuota = activities;
  assert.equal(seg1Fetches, 1, "seg/1 fetched exactly once");
  assert.equal(removedRanges.length, 0, "never evicts inside the playhead's active 10 s GOP (t=6 in seg/0)");

  // Even if step is poked repeatedly while playhead is frozen at t=6, seg/1 is NOT re-fetched
  // and onActivity (the stall watchdog) is NOT reset.
  feeder.poke();
  await tick();
  assert.equal(seg1Fetches, 1, "cached pending bytes prevent duplicate network fetches");
  assert.equal(activities, activitiesAfterQuota, "rejected quota retries never reset the stall watchdog");

  // Once playback advances >= 1s and quota frees up, the cached seg/1 bytes append cleanly without re-fetching.
  quotaActive = false;
  video.currentTime = 7.5;
  feeder.poke();
  await tick();
  assert.equal(seg1Fetches, 1, "appended seg/1 from cached bytes with zero re-downloads");
  assert.ok(activities > activitiesAfterQuota, "real append signals activity");
  feeder.destroy();
});

test("screenCaps reports device form factor for phone, tablet, and desktop browsers", () => {
  const phone = loadRemoteHelpers({ navigator: PIXEL });
  assert.equal(phone.api.screenCaps().form, "phone");

  const ipad = loadRemoteHelpers({
    navigator: { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15", maxTouchPoints: 5 },
  });
  assert.equal(ipad.api.screenCaps().form, "tablet");

  const desktop = loadRemoteHelpers({
    navigator: { userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36", maxTouchPoints: 0 },
  });
  assert.equal(desktop.api.screenCaps().form, "desktop");
});

test("parseWebVtt parses NOTE velvet headers, cue settings, and drops reversed spans", () => {
  const { api } = loadRemoteHelpers();
  const parsed = JSON.parse(JSON.stringify(api.parseWebVtt(
    "WEBVTT\nNOTE velvet from=0.000 until=120.000 complete=0\n\n" +
    "00:00:05.000 --> 00:00:07.500 line:6% align:left\nShibuya Station\nLine 2\n\n" +
    "00:00:10.000 --> 00:00:08.000\nReversed dropped\n",
  )));
  assert.deepEqual(parsed.note, { from: 0, until: 120, complete: false });
  assert.equal(parsed.cues.length, 1);
  assert.equal(parsed.cues[0].start, 5);
  assert.equal(parsed.cues[0].end, 7.5);
  assert.deepEqual(parsed.cues[0].line, { value: 6, pct: true });
  assert.equal(parsed.cues[0].align, "left");
  assert.equal(parsed.cues[0].text, "Shibuya Station\nLine 2");
});

test("embedded MKV subtitles render 'In this file' tag, obey Brain auto_subtitle, and stream windowed cues without flicker", async () => {
  let finishSync;
  const sync = new Promise((resolve) => { finishSync = resolve; });
  const EMBEDDED_SUBS = [
    {
      id: 0,
      sync_id: "embedded-clock",
      label: "English",
      lang: "en",
      vtt_url: "/api/v1/watch/s1/subs/0.vtt?c=cap&v=1",
      playlist_url: "/api/v1/watch/s1/subs/0.m3u8?c=cap&v=1",
      forced: false,
      origin: "embedded",
      role: "full",
      detail: "Full Subtitles [GJM]",
      progressive: true,
    },
    {
      id: 1,
      label: "English · Signs & Songs",
      lang: "en",
      vtt_url: "/api/v1/watch/s1/subs/1.vtt?c=cap&v=1",
      playlist_url: "/api/v1/watch/s1/subs/1.m3u8?c=cap&v=1",
      forced: true,
      origin: "embedded",
      role: "signs",
      detail: "Signs & Songs [GJM]",
      progressive: true,
    },
  ];
  const vttFetches = [];
  class FakeVTTCue {
    constructor(startTime, endTime, text) {
      this.startTime = startTime;
      this.endTime = endTime;
      this.text = text;
      this.snapToLines = true;
      this.line = "auto";
      this.align = "center";
    }
  }
  const routes = pickerRoutes({
    session: {
      start_secs: 0,
      subtitles: EMBEDDED_SUBS,
      auto_subtitle: 0,
      duration_secs: 240,
      preferred_subtitle_lang: "en",
    },
    info: {
      subtitles: EMBEDDED_SUBS,
      auto_subtitle: 0,
    },
  });

  let createdTracks = 0;
  let scriptTrack = null;
  const { remote, video } = await catchPicker(
    routes,
    { navigator: PIXEL, globals: { VTTCue: FakeVTTCue } },
    ({ remote: r }) => {
      const origFetch = r.sandbox.fetch;
      r.sandbox.fetch = async (url, init) => {
        const s = String(url);
        if (s.includes("/subtitles/sync?id=embedded-clock")) return sync;
        if (s.includes("/subs/0.vtt")) {
          vttFetches.push(s);
          const fromMatch = /[?&]from=([0-9.]+)/.exec(s);
          const from = fromMatch ? Number(fromMatch[1]) : 0;
          const body = s.includes("timing=embedded-clock")
            ? "WEBVTT\nNOTE velvet from=0.000 until=120.000 complete=0\n\n00:00:06.000 --> 00:00:08.000\nCorrected\n"
            : from >= 80
            ? "WEBVTT\nNOTE velvet from=90.000 until=240.000 complete=1\n\n00:02:10.000 --> 00:02:12.000 line:6%\nLater sign\n"
            : "WEBVTT\nNOTE velvet from=0.000 until=120.000 complete=0\n\n00:00:05.000 --> 00:00:07.000\nFirst line\n";
          return { ok: true, status: 200, text: async () => body };
        }
        if (s.includes("/subs/1.vtt")) {
          vttFetches.push(s);
          return {
            ok: true,
            status: 200,
            text: async () => "WEBVTT\nNOTE velvet from=0.000 until=240.000 complete=1\n\n00:00:10.000 --> 00:00:12.000 line:6%\nSigns track\n",
          };
        }
        return origFetch(url, init);
      };
      const v = r.elementById("watch-video");
      const trackList = [];
      Object.defineProperty(v, "textTracks", { configurable: true, value: trackList });
      v.addTextTrack = (kind, label, lang) => {
        createdTracks += 1;
        const cues = [];
        scriptTrack = {
          kind,
          label,
          language: lang,
          mode: "disabled",
          cues,
          addCue(c) { cues.push(c); },
          removeCue(c) {
            const idx = cues.indexOf(c);
            if (idx >= 0) cues.splice(idx, 1);
          },
        };
        trackList.push(scriptTrack);
        return scriptTrack;
      };
    },
  );
  const { api } = remote;
  await settle();

  assert.equal(api.watchState.subId, 0, "Brain auto_subtitle picked embedded Full immediately");
  assert.equal(createdTracks, 1, "creates one reusable script-owned TextTrack");
  assert.equal(scriptTrack.mode, "showing");
  assert.equal(scriptTrack.cues.length, 1);
  assert.equal(scriptTrack.cues[0].text, "First line");
  assert.ok(vttFetches[0].includes("from="), "fetched windowed VTT");

  // Picker displays "In this file" tag and Brain-composed detail.
  remote.elementById("watch-subs").dispatch("click");
  await settle();
  const rows = remote.elementById("watch-subs-list").children;
  const optionTag = (row) => row.children[0].children[0].children[0]?.textContent || "";
  const optionDetail = (row) => row.children[0].children[1]?.textContent || "";
  assert.deepEqual(rows.map(optionTag), ["", "In this file", "In this file"]);
  assert.deepEqual(rows.map(optionDetail), ["", "Full Subtitles [GJM]", "Signs & Songs [GJM]"]);

  // Advancing playhead past until - 45s prefetches the next window and appends without duplicating/removing cues.
  video.currentTime = 85;
  api.pokeSubtitles();
  await settle();
  assert.equal(scriptTrack.cues.length, 2, "second window appended alongside first");
  assert.equal(scriptTrack.cues[1].text, "Later sign");
  assert.equal(scriptTrack.cues[1].snapToLines, false);
  assert.equal(scriptTrack.cues[1].line, 6);

  finishSync(jsonReply(200, { state: "timed", variant: "embedded-clock" }));
  await settle();
  assert.equal(scriptTrack.cues.length, 1);
  assert.equal(scriptTrack.cues[0].text, "Corrected");
  assert.match(vttFetches.at(-1), /v=1&timing=embedded-clock/);
  const toggle = remote.elementById("watch-subs-list").children[2];
  assert.equal(optionDetail(toggle), "Timed to this file");
  toggle.dispatch("click", { stopPropagation() {} });
  await settle();
  assert.match(vttFetches.at(-1), /original=1/);
  assert.equal(scriptTrack.cues[0].text, "First line");
  assert.equal(createdTracks, 1);

  // Switching track swaps cues cleanly on ready while reusing the same single TextTrack.
  remote.elementById("watch-subs-list").children[3].dispatch("click", { stopPropagation() {} });
  await settle();
  assert.equal(createdTracks, 1, "still only one TextTrack created");
  assert.equal(api.watchState.subId, 1);
  assert.equal(scriptTrack.cues.length, 1);
  assert.equal(scriptTrack.cues[0].text, "Signs track");

  // Re-attaching with a new offset rebases cues in-place without another network fetch.
  const fetchesBeforeOffset = vttFetches.length;
  api.watchState.session.offset_secs = 4;
  await api.refreshSessionInfo(api.watchState.session);
  await settle();
  assert.equal(vttFetches.length, fetchesBeforeOffset, "no refetch on offset rebase");
  assert.equal(scriptTrack.cues[0].startTime, 6);
  assert.equal(scriptTrack.cues[0].endTime, 8);

  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("v3 Stage 2: swatchFor quantizes poster focus_rgb into the 5-dye Swatch Book with Oxblood fallbacks", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.swatchFor(null), "oxblood");
  assert.equal(api.swatchFor([233, 218, 187]), "oxblood", "AdaptivePalette::default() champagne resolves to oxblood");
  assert.equal(api.swatchFor([139, 124, 255]), "oxblood", "legacy iris resolves to oxblood");
  assert.equal(api.swatchFor([128, 128, 128]), "oxblood", "neutral grey resolves to oxblood");
  assert.equal(api.swatchFor([160, 28, 52]), "oxblood");
  assert.equal(api.swatchFor([220, 30, 30]), "oxblood", "deep crimson stays in oxblood");
  assert.equal(api.swatchFor([196, 78, 42]), "rust");
  assert.equal(api.swatchFor([218, 140, 32]), "ochre");
  assert.equal(api.swatchFor([40, 152, 92]), "bottle");
  assert.equal(api.swatchFor([28, 126, 178]), "teal");
  assert.equal(api.swatchFor([110, 60, 200]), "oxblood", "violet stays in oxblood instead of drifting to teal");
  assert.equal(api.swatchFor([180, 56, 190]), "oxblood");
  assert.equal(Object.keys(api.SWATCH_BOOK).length, 5);
});

test("v3 Stage 2: Watch Here bottom tab stages confirmation without pausing the TV until Watch here is tapped", async () => {
  let commits = 0;
  const { remote } = watchRemote(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => {
      commits++;
      return [200, { state: "confirmed", watch: WATCH_VOD }];
    },
  }));
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  await settle();
  assert.equal(remote.elementById("mode-here").hidden, true, "Watch Here tab stays collapsed while idle");

  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  assert.equal(remote.elementById("mode-here").hidden, false, "Watch Here tab expands when a catchable stream plays");

  // Tapping the Watch Here tab opens the staged commit pane and does NOT pause/commit the TV.
  remote.elementById("mode-here").dispatch("click");
  await settle();
  assert.equal(commits, 0, "tab tap never commits or pauses the TV");
  assert.equal(remote.elementById("watch-ready").hidden, false, "staged Watch Here confirmation pane is shown");
  assert.equal(remote.elementById("now-live").hidden, true);
  assert.equal(remote.elementById("panel-remote").hidden, true);
  assert.equal(remote.api.dyeView.herePreview, true);

  // Arrowing left from Watch Here back to Remote closes the staged pane and restores the remote controls.
  const modebar = remote.elementById("modebar");
  const modeRemote = remote.elementById("mode-remote");
  const modeHere = remote.elementById("mode-here");
  const modeBrowse = remote.elementById("mode-browse");
  modeRemote.dataset.mode = "remote";
  modeHere.dataset.mode = "here";
  modeBrowse.dataset.mode = "browse";
  modebar.children = [modeRemote, modeHere, modeBrowse];
  remote.sandbox.document.activeElement = modeHere;
  modebar.dispatch("keydown", { key: "ArrowLeft", preventDefault() {} });
  await settle();
  assert.equal(remote.api.dyeView.herePreview, false);
  assert.equal(remote.elementById("watch-ready").hidden, true, "ArrowLeft back to Remote closes #watch-ready");
  assert.equal(remote.elementById("panel-remote").hidden, false);

  // Re-opening and tapping Back to remote returns cleanly without touching the TV.
  remote.elementById("mode-here").dispatch("click");
  await settle();
  remote.elementById("watch-ready-cancel").dispatch("click");
  await settle();
  assert.equal(commits, 0);
  assert.equal(remote.elementById("watch-ready").hidden, true);
  assert.equal(remote.elementById("now-live").hidden, false);

  // Opening the staged pane again and tapping the explicit Watch here commit button starts playback.
  remote.elementById("mode-here").dispatch("click");
  remote.elementById("watch-ready-commit").dispatch("click");
  await settle();
  assert.equal(commits, 1, "explicit commit button triggers catch");
  assert.equal(remote.elementById("watch-ready").hidden, true);

  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("v3 Stage 2: Velvet Pad gestures (tap, swipe, offline single-toast, long-press drag lock) and bedside HTML placement", async () => {
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const stageIdx = html.indexOf('id="watch-stage"');
  const bodyIdx = html.indexOf('class="watch-body"');
  const bedsideIdx = html.indexOf('id="watch-bedside"');
  assert.ok(stageIdx > 0 && bodyIdx > stageIdx && bedsideIdx > bodyIdx, "bedside controls stay inside .watch-body outside #watch-stage");

  const { remote } = watchRemote(catchRoutes());
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  await settle();

  const pad = remote.elementById("velvet-pad");
  const sentActions = () => remote.socket.sent.filter((m) => m?.type === "dpad").map((m) => m.action);

  // 1. Tap sends select.
  pad.dispatch("pointerdown", { isPrimary: true, button: 0, pointerId: 1, clientX: 100, clientY: 100 });
  pad.dispatch("pointerup", { isPrimary: true, button: 0, pointerId: 1, clientX: 102, clientY: 101 });
  assert.deepEqual(sentActions(), ["select"]);

  // 2. Swipe sends directional move; dragging after long-press is ignored until lift.
  pad.dispatch("pointerdown", { isPrimary: true, button: 0, pointerId: 2, clientX: 100, clientY: 100 });
  pad.dispatch("pointermove", { isPrimary: true, button: 0, pointerId: 2, clientX: 140, clientY: 100 });
  pad.dispatch("pointerup", { isPrimary: true, button: 0, pointerId: 2, clientX: 140, clientY: 100 });
  assert.deepEqual(sentActions(), ["select", "right"]);

  pad.dispatch("pointerdown", { isPrimary: true, button: 0, pointerId: 3, clientX: 100, clientY: 100 });
  await new Promise((r) => setTimeout(r, 540));
  pad.dispatch("pointermove", { isPrimary: true, button: 0, pointerId: 3, clientX: 200, clientY: 100 });
  pad.dispatch("pointerup", { isPrimary: true, button: 0, pointerId: 3, clientX: 200, clientY: 100 });
  assert.deepEqual(sentActions(), ["select", "right", "long_select"], "dragging after long-press never sends stray directions");

  // 3. Offline swipe cancels on first failure without spamming extra commands.
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, online: false, now_playing: null }] });
  await settle();
  const beforeOffline = sentActions().length;
  pad.dispatch("pointerdown", { isPrimary: true, button: 0, pointerId: 4, clientX: 100, clientY: 100 });
  pad.dispatch("pointermove", { isPrimary: true, button: 0, pointerId: 4, clientX: 140, clientY: 100 });
  pad.dispatch("pointermove", { isPrimary: true, button: 0, pointerId: 4, clientX: 200, clientY: 100 });
  pad.dispatch("pointerup", { isPrimary: true, button: 0, pointerId: 4, clientX: 200, clientY: 100 });
  assert.equal(sentActions().length, beforeOffline, "offline swipe never sends dpad commands");
});

test("v3 Stage 2: Velvet Pad switch toggles surfaces and inline bedside controls stay synced", async () => {
  const { remote } = await caught();
  const { api } = remote;

  // Pad switch toggles D-Pad and Velvet Pad surfaces cleanly.
  assert.equal(api.dyeView.padMode, "dpad");
  assert.equal(remote.elementById("dpad").hidden, false);
  assert.equal(remote.elementById("velvet-pad").hidden, true);
  api.applyPadMode("velvet", { persist: true });
  assert.equal(api.dyeView.padMode, "velvet");
  assert.equal(remote.elementById("dpad").hidden, true);
  assert.equal(remote.elementById("velvet-pad").hidden, false);
  assert.match(remote.elementById("ok-hint").textContent, /Swipe/);

  // Direct setSleep syncs both #watch-sleep-value and inline #watch-sleep-live.
  api.setSleep(30);
  assert.equal(api.watchState.sleep.step, 30);
  assert.equal(remote.elementById("watch-sleep-value").textContent, "30 min");
  assert.equal(remote.elementById("watch-sleep-live").textContent, "30 min");
  api.setSleep("off");
  assert.equal(remote.elementById("watch-sleep-live").textContent, "");

  // Inline Late-night audio switch stays synced with session.night_mix.
  const inlineNight = remote.elementById("watch-night-inline");
  assert.equal(inlineNight.getAttribute("aria-checked"), "false");

  remote.elementById("watch-stop").dispatch("click");
  await settle();
});

test("v3 feedback: Browse filter load preserves grid height/tiles until swap and includes History shelf", async () => {
  let resolveSecond;
  const secondPage = new Promise((resolve) => { resolveSecond = resolve; });
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path.includes("trending_movies")) {
        return jsonReply(200, { items: [{ id: "tmdb:movie:1", kind: "movie", title: "Heat", year: 1995 }], has_more: false });
      }
      if (path.includes("genre%3Amovie%3A878")) {
        return await secondPage;
      }
      return jsonReply(200, {});
    },
  });
  const { api } = remote;

  // History shelf is appended when includeHistory is true without breaking default shelfGroupsFor tests.
  const withHistory = plain(api.shelfGroupsFor("movies", [
    { id: "trending_movies", label: "Trending", section: "movies", group: "trending" },
  ], { includeHistory: true }));
  assert.deepEqual(withHistory.map((g) => g.key), ["trending", "history"]);
  assert.equal(withHistory[1].feed, "history_movies");

  const grid = remote.elementById("browse-grid");
  grid.offsetHeight = 1400;
  await api.loadFeed("trending_movies");
  assert.equal(grid.children.length, 1);

  // Start loading another filter: existing tile stays mounted and minHeight locks until swap.
  const pending = api.loadFeed("genre:movie:878");
  assert.equal(grid.children.length, 1, "grid must not collapse synchronously before next feed resolves");
  assert.equal(grid.style.minHeight, "1400px");
  assert.equal(grid.dataset.loading, "true");

  resolveSecond(jsonReply(200, { items: [{ id: "tmdb:movie:2", kind: "movie", title: "Blade Runner", year: 1982 }], has_more: false }));
  await pending;
  assert.equal(grid.children.length, 1);
  assert.equal(grid.children[0].dataset.id, "tmdb:movie:2");
  assert.equal(grid.style.minHeight, "");
  assert.equal(grid.dataset.loading, undefined);
});

test("v3 feedback: setup token URL extraction, verification, Real-Debrid 401 unlock, and preserved API input", async () => {
  const VALID_TOKEN = "a".repeat(64);
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url, init = {}) => {
      const path = String(url);
      const token = init?.headers?.["X-Velvet-Setup-Token"] || init?.headers?.["x-velvet-setup-token"];
      const unlocked = token === VALID_TOKEN;
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, {
          needs_setup: false,
          require_auth: false,
          setup_token_required: true,
          setup_unlocked: unlocked,
          brain_name: "Living Room Brain",
          lan_url: "http://192.168.1.5:7420",
          slots: [
            { slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true },
            { slot: "realdebrid", label: "Real-Debrid", role: "debrid", auth_mode: "oauth_device", configured: false },
            { slot: "torbox", label: "TorBox", role: "debrid", auth_mode: "api_key", configured: true },
          ],
        });
      }
      if (path.startsWith("/api/v1/setup/auth/realdebrid/start") || path === "/api/v1/setup/secrets") {
        if (!unlocked) {
          return jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" });
        }
        if (path.startsWith("/api/v1/setup/auth/realdebrid/start")) {
          return jsonReply(200, { session_id: "s1", user_code: "ABCD-1234", verification_url: "https://real-debrid.com/device", expires_in_secs: 600, interval_secs: 5 });
        }
        return jsonReply(200, { slot: "realdebrid", configured: true, persisted: true, validated: true, needs_setup: false });
      }
      if (path.startsWith("/api/v1/setup/")) {
        if (!unlocked) return jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "locked" });
        return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
      }
      return jsonReply(200, {});
    },
  });
  const { api } = remote;

  // Token extraction handles both raw tokens and full setup URLs.
  assert.equal(api.extractSetupTokenInput(`http://192.168.1.50:7420/remote#setup?token=${VALID_TOKEN}`), VALID_TOKEN);
  assert.equal(api.extractSetupTokenInput(VALID_TOKEN), VALID_TOKEN);

  // computeEssentials recognizes TorBox/AllDebrid too.
  assert.equal(api.computeEssentials({
    slots: [
      { slot: "tmdb", role: "catalog", configured: true },
      { slot: "torbox", role: "debrid", configured: true },
    ],
  }).hasDebrid, true);

  // Open Setup tab on a locked brain: token gate shows proactively, redundant Ready badges stay hidden.
  api.openSetupSheet("setup");
  await settle();
  assert.equal(remote.elementById("setup-token-gate").hidden, false);
  assert.equal(remote.elementById("tab-setup-badge").hidden, true, "no redundant Ready tab badge");
  assert.equal(remote.elementById("setup-progress-pill").hidden, true, "no redundant Ready progress pill");

  // Submitting a garbage token keeps the gate open with an error (never claims unlocked).
  const tokenInput = remote.elementById("setup-token-input");
  tokenInput.value = "wrong-token";
  remote.elementById("setup-token-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(remote.elementById("setup-token-gate").hidden, false);
  assert.equal(remote.elementById("setup-token-error").hidden, false);

  // Pasting a full setup URL unlocks cleanly and enables Lock session.
  tokenInput.value = `http://192.168.1.5:7420/remote#setup?token=${VALID_TOKEN}`;
  remote.elementById("setup-token-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(api.setupView.unlocked, true);
  assert.equal(remote.elementById("setup-token-gate").hidden, true);
  assert.equal(remote.elementById("setup-token-clear").hidden, false);
});

test("v3 feedback: Preferences tab syncs subtitle, audio, and skip-step prefs with Brain and stage", async () => {
  const posted = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url, init = {}) => {
      const path = String(url);
      if (path === "/api/v1/playback/prefs") {
        if (init.method === "POST") {
          const body = JSON.parse(init.body);
          posted.push(body);
          return jsonReply(200, { ...body, rev: posted.length });
        }
        return jsonReply(200, {
          subtitle_default: "on",
          subtitle_lang: "en",
          subtitle_style: "minimal",
          subtitle_size: "default",
          subtitle_color: "white",
          subtitle_position: "default",
          seek_step_secs: 15,
          rev: 0,
        });
      }
      return jsonReply(200, {});
    },
  });
  const { api } = remote;

  await api.loadPlaybackPrefs();
  assert.equal(api.playbackPrefsView.subtitle_lang, "en");

  await api.patchPlaybackPrefs({ subtitle_style: "glass", subtitle_size: "large", seek_step_secs: 30 });
  assert.equal(posted.length, 1);
  assert.equal(api.playbackPrefsView.subtitle_style, "glass");
  assert.equal(api.playbackPrefsView.seek_step_secs, 30);
  assert.equal(remote.elementById("watch-stage").dataset.subStyle, "glass");
  assert.equal(remote.elementById("watch-stage").dataset.subSize, "large");
  assert.equal(remote.elementById("watch-back").textContent, "−30");
  assert.equal(remote.elementById("watch-forward").textContent, "+30");
  assert.equal(remote.elementById("pref-sub-opacity-row").hidden, false, "Glass style reveals opacity selector");

  // Saved viewers can be removed cleanly.
  remote.sandbox.localStorage.setItem("velvet.viewers", JSON.stringify(["Alex", "Sam"]));
  api.removeViewer("Alex");
  assert.deepEqual(JSON.parse(remote.sandbox.localStorage.getItem("velvet.viewers")), ["Sam"]);
});

test("v3 feedback: Real-Debrid OAuth click and manual API key Enter on 401 scroll to unlock gate and keep pasted key", async () => {
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, {
          needs_setup: false,
          require_auth: false,
          setup_token_required: true,
          setup_unlocked: false,
          slots: [
            { slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true },
            { slot: "realdebrid", label: "Real-Debrid", role: "debrid", auth_mode: "oauth_device", configured: false },
          ],
        });
      }
      if (path.startsWith("/api/v1/setup/")) {
        return jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" });
      }
      return jsonReply(200, {});
    },
  });
  const { api } = remote;
  const findAll = (root, pred, out = []) => {
    if (!root) return out;
    if (pred(root)) out.push(root);
    for (const c of root.children || []) findAll(c, pred, out);
    return out;
  };

  api.openSetupSheet("setup");
  await settle();

  const groups = remote.elementById("setup-groups");
  const body = remote.elementById("setup-sheet-body");
  // Configured TMDb card uses a quiet dot instead of a green "Configured" status pill.
  const pills = findAll(groups, (n) => n.className === "status-pill");
  assert.equal(pills.some((p) => /configured|ready/i.test(p.textContent)), false, "no redundant Configured/Ready pills on cards");

  // 1. Clicking "Sign in with Real-Debrid" while scrolled down scrolls back to #setup-token-gate and warns.
  const rdCard = findAll(groups, (n) => n.dataset?.slot === "realdebrid")[0];
  assert.ok(rdCard, "Real-Debrid slot card rendered");
  const oauthForm = findAll(rdCard, (n) => n.className === "secret-form")[0];
  body.scrollTop = 420;
  oauthForm.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(body.scrollTop, 0, "401 on Real-Debrid sign-in scrolls unlock gate into view");
  assert.equal(remote.elementById("setup-token-gate").hidden, false);

  // 2. Switching to manual API key, pasting a token, and pressing Enter on 401 preserves the pasted key.
  const manualToggle = findAll(rdCard, (n) => n.className === "subtle-toggle")[0];
  manualToggle.dispatch("click");
  const keyForm = findAll(rdCard, (n) => n.className === "secret-form")[0];
  const keyInput = findAll(keyForm, (n) => n.id === "secret-realdebrid")[0];
  assert.ok(keyInput, "Real-Debrid manual API key input rendered");
  keyInput.value = "rd-pasted-api-key-1234";
  body.scrollTop = 500;
  keyForm.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(keyInput.value, "rd-pasted-api-key-1234", "pasted API token must survive 401 without wiping");
  assert.equal(body.scrollTop, 0, "401 on manual API key Enter scrolls unlock gate into view");
});

test("v3 feedback round 2: logo tap + pull-to-refresh, TV dedup, zero-shift filter swap, and SFX/speaker subtitle preview", async () => {
  let reloads = 0;
  let resolveSecond;
  const secondPage = new Promise((resolve) => { resolveSecond = resolve; });
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path.includes("trending_movies")) {
        return jsonReply(200, { items: [{ id: "tmdb:movie:1", kind: "movie", title: "Heat", year: 1995 }], has_more: false });
      }
      if (path.includes("genre%3Amovie%3A878")) return await secondPage;
      return jsonReply(200, {});
    },
  });
  remote.sandbox.location.reload = () => { reloads += 1; };
  const { api } = remote;

  // 1. Tapping the velvet wordmark refreshes the page.
  remote.elementById("wordmark-refresh").dispatch("click");
  assert.equal(reloads, 1);

  // Pull-to-refresh gesture at scrollY=0 refreshes on release past threshold.
  remote.sandbox.window.scrollY = 0;
  remote.documentDispatch("touchstart", { touches: [{ clientX: 100, clientY: 80 }], target: {} });
  remote.documentDispatch("touchmove", { touches: [{ clientX: 100, clientY: 250 }], cancelable: true, preventDefault() {} });
  assert.equal(remote.elementById("ptr-indicator").dataset.state, "ready");
  remote.documentDispatch("touchend", {});
  assert.equal(reloads, 2);

  // 2. Duplicate offline TVs with the same (name, model) collapse cleanly in the TV switcher row.
  await api.connect();
  remote.socket.receive({
    type: "device_list",
    devices: [
      { device_id: "duckie-old-1", name: "Living Room Fire TV", model: "AFTDCT31", online: false },
      { device_id: "duckie-live-2", name: "Living Room Fire TV", model: "AFTDCT31", online: true },
      { device_id: "duckie-old-3", name: "Living Room Fire TV", model: "AFTDCT31", online: false },
      { device_id: "sabrina-1", name: "Chromecast (sabrina)", model: "sabrina", online: false },
    ],
  });
  const shown = api.visibleDevices();
  assert.equal(shown.length, 2);
  assert.equal(shown.find((d) => d.model === "AFTDCT31")?.id, "duckie-live-2");

  // 3. Switching categories while tiles are visible leaves #browse-status empty (no vertical slide-down).
  await api.loadFeed("trending_movies");
  const pending = api.loadFeed("genre:movie:878");
  assert.equal(remote.elementById("browse-status").textContent, "", "status line stays empty during in-place category swap");
  resolveSecond(jsonReply(200, { items: [{ id: "tmdb:movie:2", kind: "movie", title: "Arrival", year: 2016 }], has_more: false }));
  await pending;

  // 4. Subtitle preview carries SFX/speaker toggles and explicit label in HTML.
  await api.patchPlaybackPrefs({ subtitle_stream_styling: "velvet", subtitle_speaker_sfx: false });
  assert.equal(remote.elementById("pref-sub-preview").dataset.subStream, "velvet");
  assert.equal(remote.elementById("pref-sub-preview").dataset.subSfx, "false");
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  assert.match(html, /Subtitle preview/i);
  assert.match(html, /sub-preview-sfx/);
  assert.match(html, /sub-preview-speaker/);
});

/* ---------- Setup: local libraries, media servers & plugins (#106, #102) ---------- */

const SETUP_TOKEN = "tok-secret-123";
const tokenSession = (token) => ({
  getItem: (k) => (k === "velvet.setup_token" ? token : null),
  setItem() {},
  removeItem() {},
});

function walk(node, visit) {
  visit(node);
  for (const child of node.children || []) walk(child, visit);
}
function textOf(node) {
  const parts = [];
  walk(node, (n) => { if (n.textContent) parts.push(n.textContent); });
  return parts.join(" ");
}
function findAll(node, pred) {
  const out = [];
  walk(node, (n) => { if (pred(n)) out.push(n); });
  return out;
}
const byClass = (node, cls) => findAll(node, (n) => String(n.className || "").split(" ").includes(cls));
const byAction = (node, action) => findAll(node, (n) => n.dataset?.action === action)[0];
const visibleFeedback = (node) => byClass(node, "slot-feedback").map((n) => ({ state: n.dataset.state, text: textOf(n) }));

/** Every string the DOM holds: text, values, placeholders and attributes. */
function domStrings(node) {
  const out = [];
  walk(node, (n) => {
    for (const key of ["textContent", "value", "placeholder", "id", "name", "className"]) {
      if (typeof n[key] === "string" && n[key]) out.push(n[key]);
    }
    for (const value of Object.values(n.dataset || {})) out.push(String(value));
    for (const attr of ["aria-label", "aria-describedby", "title", "href", "data-value"]) {
      const v = n.getAttribute?.(attr);
      if (v) out.push(v);
    }
  });
  return out.join("\n");
}

function sourcesRemote(routes, { token = null } = {}) {
  const calls = [];
  const fetchImpl = async (url, init = {}) => {
    const method = init.method || "GET";
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ url: String(url), method, body, headers: init.headers || {} });
    const handler = routes[`${method} ${url}`];
    if (!handler) return jsonReply(404, {});
    return typeof handler === "function" ? handler(body, calls) : handler;
  };
  const remote = loadRemoteHelpers({
    fetchImpl,
    dom: true,
    globals: token ? { sessionStorage: tokenSession(token) } : {},
  });
  const [libraries, servers, plugins] = remote.api.ensureSourceSections();
  return { remote, api: remote.api, calls, sections: { libraries, servers, plugins } };
}

const LIB_ONLINE = {
  id: "movies",
  name: "Movies",
  path: "/Volumes/Media/Movies",
  kind: "movies",
  enabled: true,
  removable: false,
  sentinel: null,
  status: "online",
  diagnostic: { ok: true, status: "ready", os: "macos", checks: [], sentinel: { status: "not_configured" } },
  counts: { indexed_files: 1204, matched_files: 1180, missing_files: 3 },
  scan: { state: "idle", last_result: "online", last_scan_at: new Date(Date.now() - 4 * 60000).toISOString(), scan_ms: 8200 },
};
const MAC_PERMISSION = {
  ok: false,
  status: "blocked",
  os: "macos",
  checks: [
    { id: "path_policy", status: "passed" },
    { id: "safe_open", status: "failed", issue: { code: "permission_denied", message: "velvet-brain can’t open this folder" } },
    { id: "mount", status: "skipped" },
  ],
  issue: {
    code: "permission_denied",
    message: "velvet-brain can’t open this folder",
    remediation: "Grant velvet-brain access in System Settings → Privacy & Security → Files & Folders (or Full Disk Access for external drives), then restart the Velvet service.",
  },
  sentinel: { status: "not_configured" },
};
const LIB_BLOCKED = { ...LIB_ONLINE, id: "anime", name: "Anime", path: "/Volumes/Ext/Anime", kind: "anime", status: "pending", diagnostic: MAC_PERMISSION, counts: { indexed_files: 0, matched_files: 0, missing_files: 0 }, scan: { state: "idle" } };
const LIB_OFF = { ...LIB_ONLINE, id: "kids", name: "Kids", path: "/Volumes/Media/Kids", enabled: false, status: "disabled" };

test("Local Libraries: counts instead of a Ready badge, macOS Privacy & Security remediation, and Off for disabled folders", async () => {
  const { api, sections } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [LIB_ONLINE, LIB_BLOCKED, LIB_OFF], config_writable: true, os: "macos" }),
  });
  await api.loadSource("libraries");
  const section = sections.libraries;
  assert.equal(section.hidden, false);
  const cards = byClass(section, "source-card");
  assert.equal(cards.length, 3);
  const [online, blocked, off] = cards;

  // Healthy: no status pill at all, just hardware-truth counts and the last scan.
  assert.equal(byClass(online, "status-pill").length, 0);
  assert.equal(byClass(online, "source-stat")[0].textContent, "1,204 files · 1,180 matched · 3 missing");
  assert.match(textOf(online), /Last scan 4m ago · took 8s/);
  assert.match(textOf(online), /\/Volumes\/Media\/Movies/);
  assert.equal(online.dataset.configured, "true");

  // Blocked: one pill, an OS-specific fix with the brain's own steps.
  assert.equal(byClass(blocked, "status-pill")[0].textContent, "Needs attention");
  const fix = byClass(blocked, "source-fix")[0];
  assert.equal(fix.dataset.os, "macos");
  assert.equal(byClass(fix, "source-fix-title")[0].textContent, "Allow access in macOS Privacy & Security");
  assert.match(byClass(fix, "source-fix-steps")[0].textContent, /Full Disk Access/);

  // Disabled: Off, no counts, Rescan disabled, switch unchecked.
  assert.equal(byClass(off, "status-pill")[0].textContent, "Off");
  assert.equal(byClass(off, "source-stat").length, 0);
  assert.equal(byAction(off, "rescan").disabled, true);
  assert.equal(byAction(off, "toggle").getAttribute("aria-checked"), "false");
  assert.equal(byAction(off, "toggle").getAttribute("role"), "switch");
});

test("remediation titles and summaries follow the brain's OS and issue code", () => {
  const { api } = loadRemoteHelpers();
  assert.equal(api.remediationTitle("windows", "permission_denied"), "Give the brain access to this folder in Windows");
  assert.equal(api.remediationTitle("linux", "permission_denied"), "Fix folder permissions");
  assert.equal(api.remediationTitle("windows", "protected_root"), "Windows protects this folder");
  assert.equal(api.remediationTitle("macos", "removable_not_mounted"), "Plug in the drive");
  assert.equal(api.remediationTitle("linux", "sentinel_missing"), "Check the marker file");
  assert.equal(api.remediationTitle("linux", "something_new"), "Needs attention");
  assert.deepEqual(plain(api.diagnosticSummary({ status: "blocked" })), { state: "error", message: "Velvet can’t use this folder yet." });
  assert.equal(api.diagnosticSummary({ status: "warning" }).state, "warn");
  assert.equal(api.diagnosticSummary({ status: "ready" }).state, "ok");

  const lib = (over) => api.readLibrariesResponse({ libraries: [{ ...LIB_ONLINE, ...over }] }).libraries[0];
  assert.equal(api.libraryPill(lib({})), null);
  assert.equal(api.libraryPill(lib({ scan: { state: "running" } })).label, "Scanning…");
  assert.equal(api.libraryPill(lib({ status: "pending", diagnostic: null })).label, "Not scanned yet");
  assert.equal(api.libraryPill(lib({ status: "offline", diagnostic: null })).label, "Offline");
  assert.equal(api.libraryCountsLine(lib({ counts: { indexed_files: 1, matched_files: 0, missing_files: 0 } })), "1 file · 0 matched");
});

test("Add folder is test-before-save: a blocked folder shows its checks and fix, editing the path re-tests, and only a passing folder can be added", async () => {
  const added = { ...LIB_ONLINE, id: "films", name: "Films", path: "/Volumes/Media/Films", status: "pending", scan: { state: "running" }, counts: { indexed_files: 0, matched_files: 0, missing_files: 0 } };
  let testReply = jsonReply(200, MAC_PERMISSION);
  const { api, calls, sections } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [], config_writable: true, os: "macos" }),
    "POST /api/v1/setup/local-libraries/test": () => testReply,
    "POST /api/v1/setup/local-libraries": jsonReply(201, { library: added, needs_setup: false, setup_completed: false }),
  });
  await api.loadSource("libraries");
  const add = api.sourcesView().libraries.dom.add;
  assert.equal(add.path.placeholder, "/Volumes/Media/Movies");
  add.addBtn.dispatch("click");
  assert.equal(add.form.hidden, false);

  // Empty path: a calm inline error, no request.
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(calls.filter((c) => c.method === "POST").length, 0);
  assert.equal(add.path.getAttribute("aria-invalid"), "true");

  add.path.value = "/Volumes/Ext/Anime";
  add.path.dispatch("input");
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  const testCall = calls.find((c) => c.url.endsWith("/local-libraries/test"));
  assert.deepEqual(testCall.body, { path: "/Volumes/Ext/Anime", removable: false });
  assert.equal(add.save.dataset.step, "test", "a blocked folder can never be added");
  assert.equal(add.testSlot.hidden, false);
  assert.match(textOf(add.testSlot), /Velvet can’t use this folder yet/);
  assert.match(textOf(add.testSlot), /Allow access in macOS Privacy & Security/);
  const checks = byClass(add.testSlot, "source-check");
  assert.deepEqual(checks.map((c) => c.dataset.status), ["passed", "failed", "skipped"]);
  assert.match(textOf(checks[1]), /Opens safely/);
  assert.equal(add.path.getAttribute("aria-invalid"), "true");

  // A new path invalidates the old result; a passing folder unlocks Add and names itself.
  add.path.value = "/Volumes/Media/Films";
  add.path.dispatch("input");
  assert.equal(add.testSlot.hidden, true);
  testReply = jsonReply(200, { ok: true, status: "ready", os: "macos", checks: [{ id: "path_policy", status: "passed" }], sentinel: { status: "not_configured" } });
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(add.save.dataset.step, "add");
  assert.equal(add.name.value, "Films");

  // Choosing a kind with the radiogroup, then Add.
  const series = add.kind.buttons.find((b) => b.dataset.value === "series");
  series.dispatch("click");
  assert.equal(series.getAttribute("aria-checked"), "true");
  assert.equal(series.tabIndex, 0);
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  const addCall = calls.find((c) => c.method === "POST" && c.url === "/api/v1/setup/local-libraries");
  assert.deepEqual(addCall.body, { name: "Films", path: "/Volumes/Media/Films", kind: "series", removable: false });
  assert.equal(add.form.hidden, true);
  assert.equal(add.path.value, "");
  const card = byClass(sections.libraries, "source-card")[0];
  assert.deepEqual(visibleFeedback(card)[0], { state: "ok", text: "Films added Scanning it now. Titles appear as they’re matched." });
  assert.equal(byClass(card, "status-pill")[0].textContent, "Scanning…");
});

test("removable drives send their marker file, and the brain's 409/422 codes read as plain sentences", async () => {
  const { api, calls } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [], config_writable: true, os: "windows" }),
    "POST /api/v1/setup/local-libraries/test": jsonReply(429, { code: "PREFLIGHT_BUSY", error: "another folder inspection is already in progress", hint: "Wait a moment and retry." }),
  });
  await api.loadSource("libraries");
  const add = api.sourcesView().libraries.dom.add;
  assert.equal(add.path.placeholder, "D:\\Movies");
  add.addBtn.dispatch("click");
  add.path.value = "E:\\Films";
  add.removable.checked = true;
  add.sentinel.value = ".velvet-library";
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.deepEqual(calls.at(-1).body, { path: "E:\\Films", removable: true, sentinel: ".velvet-library" });
  const fb = visibleFeedback(add.feedback)[0];
  assert.equal(fb.state, "error");
  assert.match(fb.text, /another folder inspection is already in progress Wait a moment and retry\./);

  assert.equal(api.sourceErrorFeedback({ code: "LIBRARY_DISABLED" }, "x").message, "Turn the library on before rescanning it.");
  assert.equal(api.sourceErrorFeedback({ code: "CHECKSUM_MISMATCH" }, "x").message, "The download didn’t match that SHA-256, so nothing was installed.");
  assert.equal(api.sourceErrorFeedback({ code: "VALIDATION_FAILED", status: 502 }, "x").message, "Couldn’t reach that server.");
});

test("a library switches between TMDb and its own .nfo details, and keeps the setting on an error", async (t) => {
  let precedence;
  let fail = false;
  const lib = () => ({ ...LIB_ONLINE, ...(precedence ? { nfo_precedence: precedence } : {}) });
  const { api, calls, sections, remote } = sourcesRemote({
    // An older brain doesn't send the field: that is the default.
    "GET /api/v1/setup/local-libraries": () => jsonReply(200, { libraries: [lib()], config_writable: true, os: "linux" }),
    "PATCH /api/v1/setup/local-libraries/movies": (body) => {
      if (fail) return jsonReply(500, { error: "could not persist local library configuration" });
      precedence = body.nfo_precedence;
      return jsonReply(200, { library: lib(), needs_setup: false, setup_completed: false });
    },
  });
  remote.elementById("setup-sheet").showModal();
  t.after(() => api.resetSourceForms());
  await api.loadSource("libraries");
  const toggle = () => byAction(byClass(sections.libraries, "source-card")[0], "nfo");
  const patches = () => plain(calls.filter((c) => c.method === "PATCH").map((c) => c.body));
  assert.equal(toggle().getAttribute("aria-checked"), "false");
  toggle().dispatch("click");
  await settle();
  assert.equal(toggle().getAttribute("aria-checked"), "true");
  toggle().dispatch("click");
  await settle();
  assert.equal(toggle().getAttribute("aria-checked"), "false");
  assert.deepEqual(patches(), [{ nfo_precedence: "prefer_nfo" }, { nfo_precedence: "fallback" }]);
  fail = true;
  toggle().dispatch("click");
  await settle();
  assert.equal(toggle().getAttribute("aria-checked"), "false");
  assert.match(visibleFeedback(byClass(sections.libraries, "source-card")[0])[0].text, /could not persist/);
});

test("a library toggles with PATCH, rescans with live counts, and removes only after an inline confirm", async (t) => {
  let scanState = "idle";
  let counts = LIB_ONLINE.counts;
  const libsReply = () => jsonReply(200, { libraries: [{ ...LIB_ONLINE, scan: { ...LIB_ONLINE.scan, state: scanState }, counts }], config_writable: true, os: "macos" });
  const { api, calls, sections, remote } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": libsReply,
    "PATCH /api/v1/setup/local-libraries/movies": (body) => jsonReply(200, { library: { ...LIB_ONLINE, enabled: body.enabled, status: body.enabled ? "online" : "disabled" }, needs_setup: false, setup_completed: false }),
    "POST /api/v1/setup/local-libraries/movies/rescan": () => { scanState = "running"; return jsonReply(202, { id: "movies", job_id: "j1", state: "running", coalesced: false }); },
    "DELETE /api/v1/setup/local-libraries/movies": jsonReply(200, { id: "movies", removed: true, needs_setup: false }),
  });
  api.setSourcePollMs(5);
  remote.elementById("setup-sheet").showModal();
  t.after(() => api.resetSourceForms());
  await api.loadSource("libraries");
  const card = () => byClass(sections.libraries, "source-card")[0];

  byAction(card(), "toggle").dispatch("click");
  await settle();
  assert.deepEqual(calls.find((c) => c.method === "PATCH").body, { enabled: false });
  assert.equal(byAction(card(), "toggle").getAttribute("aria-checked"), "false");
  byAction(card(), "toggle").dispatch("click");
  await settle();
  assert.deepEqual(calls.filter((c) => c.method === "PATCH").at(-1).body, { enabled: true });

  byAction(card(), "rescan").dispatch("click");
  await settle();
  assert.equal(visibleFeedback(card())[0].text.startsWith("Rescanning…"), true);
  assert.equal(byAction(card(), "rescan").disabled, true);
  // The brain finishes; the poller picks up the new count and says so in place.
  scanState = "idle";
  counts = { indexed_files: 1210, matched_files: 1190, missing_files: 0 };
  await sleep(40);
  await settle();
  assert.deepEqual(visibleFeedback(card())[0], { state: "ok", text: "Scan finished 1,210 files · 1,190 matched" });

  byAction(card(), "remove").dispatch("click");
  const bar = byClass(card(), "confirm-bar")[0];
  assert.match(textOf(bar), /Remove Movies\? Files stay on the drive\. Watch history is kept\./);
  assert.equal(calls.some((c) => c.method === "DELETE"), false, "Remove alone never deletes");
  byAction(card(), "confirm-remove").dispatch("click");
  await settle();
  assert.equal(calls.filter((c) => c.method === "DELETE").length, 1);
});

test("a brain without a velvet.toml shows folders read-only with the host command", async () => {
  const { api, sections } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [LIB_ONLINE], config_writable: false, os: "linux" }),
  });
  await api.loadSource("libraries");
  const view = api.sourcesView().libraries;
  assert.equal(view.dom.add.card.hidden, true);
  assert.equal(view.dom.notice.hidden, false);
  assert.match(textOf(view.dom.notice), /velvet-brain library add <path>/);
  const card = byClass(sections.libraries, "source-card")[0];
  assert.equal(byAction(card, "toggle").disabled, true);
  assert.equal(byAction(card, "remove"), undefined);
});

test("setup-token gating: locked without a token, hidden on older brains, and the token travels only in its header", async () => {
  const locked = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "setup token required" }),
    "GET /api/v1/setup/plugins": jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "setup token required" }),
  });
  await locked.api.loadSourceSections();
  const libView = locked.api.sourcesView().libraries;
  assert.equal(locked.sections.libraries.hidden, false);
  assert.equal(libView.dom.locked.hidden, false);
  assert.match(textOf(libView.dom.locked), /Local folders need a setup token/);
  assert.equal(libView.dom.add.card.hidden, true);
  // Adapters answered a bare 404: an older brain, so the section stays out of the way.
  assert.equal(locked.sections.servers.hidden, true);
  assert.equal(locked.api.isSourceRouteMissing({ status: 404, code: null }), true);
  assert.equal(locked.api.isSourceRouteMissing({ status: 404, code: "LIBRARY_NOT_FOUND" }), false);

  const unlocked = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [LIB_ONLINE], config_writable: true, os: "macos" }),
    "GET /api/v1/setup/adapters": jsonReply(200, { max_adapters: 8, adapters: [] }),
    "GET /api/v1/setup/plugins": jsonReply(200, { max_plugins: 32, plugins: [] }),
  }, { token: SETUP_TOKEN });
  await unlocked.api.loadSourceSections();
  for (const call of unlocked.calls) assert.equal(call.headers["X-Velvet-Setup-Token"], SETUP_TOKEN);
  for (const section of Object.values(unlocked.sections)) {
    assert.equal(section.hidden, false);
    assert.equal(domStrings(section).includes(SETUP_TOKEN), false);
  }
});

test("Local Libraries unmatched files: parses IDs/URLs, lists files, launches Watch here, and matches via catalog or ID", async () => {
  const { api: helpers } = loadRemoteHelpers();
  assert.deepEqual(plain(helpers.parseManualMatchInput("693134")), { tmdb_id: 693134 });
  assert.deepEqual(plain(helpers.parseManualMatchInput("{tmdb-90000123}")), { tmdb_id: 90000123 });
  assert.deepEqual(plain(helpers.parseManualMatchInput("https://www.themoviedb.org/movie/693134-dune-part-two")), { tmdb_id: 693134 });
  assert.deepEqual(plain(helpers.parseManualMatchInput("https://www.themoviedb.org/tv/95396")), { tmdb_id: 95396 });
  assert.deepEqual(plain(helpers.parseManualMatchInput("tt15239678")), { imdb_id: "tt15239678" });
  assert.deepEqual(plain(helpers.parseManualMatchInput("https://www.imdb.com/title/tt15239678/")), { imdb_id: "tt15239678" });
  assert.equal(helpers.parseManualMatchInput("not an id"), null);
  assert.equal(helpers.parseManualMatchInput("0"), null);
  assert.equal(helpers.unmatchedEpisodeTag([{ season: 1, episode: 2 }]), "S01E02");
  assert.equal(helpers.unmatchedEpisodeTag([{ season: 1, episode: 2 }, { season: 1, episode: 3 }]), "S01E02–E03");

  const FILE_A = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
  const FILE_B = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
  const evilName = `<img src=x onerror=alert(1)> (2026).mp4`;
  const LIB_WITH_UNMATCHED = {
    ...LIB_ONLINE,
    id: "movies",
    counts: { indexed_files: 3, matched_files: 1, missing_files: 0 },
  };
  let watchPost = null;
  let matchPost = null;
  const { api, calls, sections, remote } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [LIB_WITH_UNMATCHED], config_writable: true, os: "linux" }),
    "GET /api/v1/local/unmatched?library_id=movies&limit=50": jsonReply(200, {
      items: [
        {
          media_id: `local:${FILE_A}`,
          file_id: FILE_A,
          uid: "loc:0000000000000001",
          library_id: "movies",
          title: "Plain Example",
          year: 2026,
          kind: "movie",
          filename: "Plain Example (2026).mp4",
          size_bytes: 2 * 1024 * 1024,
          units: [],
        },
        {
          media_id: `local:${FILE_B}`,
          file_id: FILE_B,
          uid: "loc:0000000000000002",
          library_id: "movies",
          title: evilName,
          year: 2026,
          kind: "movie",
          filename: evilName,
          size_bytes: 1500 * 1024 * 1024,
          units: [],
        },
      ],
      next: null,
    }),
    "GET /api/v1/search?q=Plain+Example&kind=movie": jsonReply(200, [
      { id: "movie:90000456", kind: "movie", title: "Plain Example", year: 2026, ids: { tmdb: 90000456 } },
    ]),
    [`POST /api/v1/setup/local-libraries/files/${FILE_A}/match`]: (body) => {
      matchPost = body;
      return jsonReply(200, {
        file_id: FILE_A,
        library_id: "movies",
        media_kind: "movie",
        title: "Plain Example",
        year: 2026,
        tmdb_id: body.tmdb_id ?? null,
        imdb_id: body.imdb_id ?? null,
        work_id: null,
        match_state: 2,
        counts: { indexed_files: 3, matched_files: 2, missing_files: 0 },
      });
    },
    "POST /api/v1/watch": (body) => {
      watchPost = body;
      return jsonReply(200, {
        sid: "sid-local-1",
        lane: "direct",
        url: "/api/v1/watch/sid-local-1/media",
        title: body.media.title,
        duration_secs: 600,
      });
    },
  }, { token: SETUP_TOKEN });

  remote.elementById("setup-sheet").showModal();
  await api.loadSource("libraries");
  const card = () => byClass(sections.libraries, "source-card")[0];
  const unmBtn = byAction(card(), "unmatched");
  assert.ok(unmBtn, "library with unmatched files should show unmatched toggle");
  assert.equal(textOf(unmBtn), "2 unmatched");

  unmBtn.dispatch("click");
  await settle();
  const unmCall = calls.find((c) => c.url.startsWith("/api/v1/local/unmatched"));
  assert.ok(unmCall, "opening unmatched fetches /api/v1/local/unmatched");
  assert.equal(unmCall.headers["X-Velvet-Setup-Token"], undefined, "unmatched read uses standard control plane, not setup token");
  const items = byClass(card(), "local-unmatched-item");
  assert.equal(items.length, 2);
  assert.match(textOf(items[0]), /Plain Example \(2026\)/);
  assert.match(textOf(items[0]), /Plain Example \(2026\)\.mp4 · 2 MB/);
  // XSS check: raw filename renders as plain text, never as an <img> tag.
  const evilTitle = byClass(items[1], "local-unmatched-title")[0];
  assert.equal(evilTitle.textContent, `${evilName} (2026)`);
  assert.equal(evilTitle.children.length, 0);

  // Open Match -> Find in catalog -> pick result -> persists via setup token and updates counts.
  byAction(items[0], "match-unmatched").dispatch("click");
  await settle();
  const findBtn = byAction(card(), "search-unmatched-catalog");
  assert.ok(findBtn);
  findBtn.dispatch("click");
  await settle();
  const pickBtn = byAction(card(), "pick-unmatched-match");
  assert.ok(pickBtn);
  assert.match(textOf(pickBtn), /Plain Example \(2026\).*TMDb 90000456/);
  pickBtn.dispatch("click");
  await settle();
  assert.deepEqual(plain(matchPost), { tmdb_id: 90000456 });
  const matchCall = calls.find((c) => c.method === "POST" && c.url.endsWith(`/files/${FILE_A}/match`));
  assert.equal(matchCall?.headers["X-Velvet-Setup-Token"], SETUP_TOKEN);
  assert.equal(byClass(card(), "local-unmatched-item").length, 1);
  assert.equal(byClass(card(), "source-stat")[0].textContent, "3 files · 2 matched");

  // Watch here directly on remaining unmatched file launches /api/v1/watch and closes setup sheet.
  byAction(byClass(card(), "local-unmatched-item")[0], "watch-unmatched").dispatch("click");
  await settle();
  assert.equal(watchPost?.media?.media_id, `local:${FILE_B}`);
  assert.equal(remote.elementById("setup-sheet").open, false);
});

const PLUGIN_TMDB = { id: "tmdb", filename: "tmdb.component.wasm", name: "TMDb", version: "2.1.0", abi: "velvet:plugin@2.0.0", roles: ["catalog", "metadata"], allowed_hosts: ["api.themoviedb.org"], bundled: true, state: "loaded" };
const PLUGIN_OPEN = { id: "opensubs", filename: "opensubs.component.wasm", name: "OpenSubtitles", version: "0.4.2", abi: "velvet:plugin@2.0.0", roles: ["subtitles"], allowed_hosts: ["api.opensubtitles.com", "dl.opensubtitles.org"], bundled: false, state: "loaded" };
const DIGEST = "ABCDEF0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789";

test("Plugins: built-in core stays read-only, third-party cards disclose hosts and interface, and remove needs confirming", async () => {
  const { api, calls, sections } = sourcesRemote({
    "GET /api/v1/setup/plugins": jsonReply(200, { max_plugins: 32, plugins: [PLUGIN_TMDB, PLUGIN_OPEN, { id: "broken", filename: "broken.component.wasm", roles: [], allowed_hosts: [], bundled: false, state: "unloaded" }] }),
    "DELETE /api/v1/setup/plugins/opensubs": jsonReply(200, { id: "opensubs", filename: "opensubs.component.wasm", removed: true, reloaded: true }),
  });
  await api.loadSource("plugins");
  const view = api.sourcesView().plugins;
  const cards = byClass(sections.plugins, "source-card");
  assert.deepEqual(cards.map((c) => c.dataset.id), ["opensubs", "broken"], "only third-party plugins get removable cards");
  assert.match(textOf(view.dom.notice), /Built-in plugins TMDb/);
  assert.match(textOf(view.dom.notice), /can’t be removed here/);
  assert.equal(byAction(view.dom.notice, "remove"), undefined);

  const [open, broken] = cards;
  assert.equal(byClass(open, "status-pill").length, 0);
  assert.match(textOf(open), /Subtitles/);
  assert.match(textOf(open), /opensubs · v0\.4\.2/);
  const facts = byClass(open, "source-fact-value").map((n) => n.textContent);
  assert.deepEqual(facts, ["api.opensubtitles.com  ·  dl.opensubtitles.org", "velvet:plugin@2.0.0", "opensubs.component.wasm"]);
  assert.equal(byClass(broken, "status-pill")[0].textContent, "Not loaded");
  assert.match(textOf(broken), /No network access/);

  byAction(open, "remove").dispatch("click");
  assert.equal(calls.some((c) => c.method === "DELETE"), false);
  byAction(open, "confirm-remove").dispatch("click");
  await settle();
  assert.equal(calls.filter((c) => c.method === "DELETE")[0].url, "/api/v1/setup/plugins/opensubs");
});

test("plugin install checks the SHA-256 and link before any request, and says exactly how the download was verified", async () => {
  let installReply = jsonReply(422, { code: "CHECKSUM_MISMATCH", error: "SHA-256 mismatch: checksum verification failed", hint: "Verify the expected SHA-256 digest and re-download from a trusted publisher." });
  const { api, calls, sections } = sourcesRemote({
    "GET /api/v1/setup/plugins": () => jsonReply(200, { max_plugins: 32, plugins: installReply.ok ? [PLUGIN_TMDB, PLUGIN_OPEN] : [PLUGIN_TMDB] }),
    "POST /api/v1/setup/plugins/install": () => installReply,
  });
  await api.loadSource("plugins");
  const add = api.sourcesView().plugins.dom.add;
  add.addBtn.dispatch("click");
  const submit = async () => { add.form.dispatch("submit", { preventDefault() {} }); await settle(); };
  const posts = () => calls.filter((c) => c.method === "POST");

  add.url.value = "https://example.com/opensubs.component.wasm";
  add.sha.value = "not-a-digest";
  await submit();
  assert.equal(posts().length, 0);
  assert.equal(add.sha.getAttribute("aria-invalid"), "true");
  assert.match(visibleFeedback(add.feedback)[0].text, /64 characters/);

  add.sha.value = "";
  add.url.value = "http://example.com/opensubs.component.wasm";
  await submit();
  assert.match(visibleFeedback(add.feedback)[0].text, /must use https/);
  add.url.value = "https://example.com/opensubs.component.wasm?token=1";
  await submit();
  assert.match(visibleFeedback(add.feedback)[0].text, /need the SHA-256/);
  add.url.value = "https://example.com/readme.txt";
  await submit();
  assert.match(visibleFeedback(add.feedback)[0].text, /\.component\.wasm/);
  assert.equal(posts().length, 0, "none of those reached the brain");

  add.url.value = "https://example.com/opensubs.component.wasm?token=1";
  add.sha.value = `sha256:${DIGEST}`;
  await submit();
  assert.deepEqual(posts()[0].body, { url: "https://example.com/opensubs.component.wasm?token=1", sha256: DIGEST.toLowerCase() });
  assert.equal(add.sha.getAttribute("aria-invalid"), "true");
  const mismatch = visibleFeedback(add.feedback)[0];
  assert.equal(mismatch.state, "error");
  assert.match(mismatch.text, /SHA-256 mismatch.*trusted publisher/);
  assert.equal(add.form.hidden, false, "a failed install keeps the form so the viewer can fix the digest");

  installReply = jsonReply(200, { installed: [PLUGIN_OPEN], filenames: ["opensubs.component.wasm"], sha256: DIGEST.toLowerCase(), verification: "explicit_sha256", source_origin: "https://example.com", reloaded: true });
  await submit();
  assert.equal(add.form.hidden, true);
  assert.equal(add.url.value, "");
  const card = byClass(sections.plugins, "source-card")[0];
  assert.deepEqual(visibleFeedback(card)[0], { state: "ok", text: "OpenSubtitles installed Matched the SHA-256 you entered · abcdef01…23456789" });

  assert.equal(api.pluginVerificationLine({ verification: "sha256sums_sibling" }), "Matched the publisher’s SHA256SUMS.txt");
  assert.equal(api.normalizeSha256(" "), "");
  assert.equal(api.normalizeSha256("abc"), null);
  assert.equal(api.pluginUrlProblem("https://user:pw@example.com/a.zip", true), "Remove the username or password from the link.");
  assert.equal(api.pluginUrlProblem("https://example.com:8443/a.tgz", true), "Plugin downloads must use the standard https port.");
  assert.equal(api.pluginUrlProblem("https://example.com/pack.tar.gz", false), null);
});

const SERVER_JELLY = { id: "den-jellyfin", kind: "jellyfin", name: "Den", origin: "https://jf.example.com", private_network: false, from_env: false, managed_on_host: false, enabled: true, sync_watch_state: false, import_watch_state: false, signed_in: true, timeout_ms: 8000, status: "ok", item_count: 2310, matched_count: 2201, server_version: "10.9.11", libraries: ["Movies", "Shows"] };
const PLEX_TOKEN = "plex-token-SECRET-xyz";

test("Media Servers: Plex test, save, auto-sync and remove never echo the token back", async () => {
  const plexInfo = { ...SERVER_JELLY, id: "attic", kind: "plex", name: "Attic", origin: "https://plex.example.com", item_count: undefined, matched_count: undefined, libraries: [] };
  let servers = [SERVER_JELLY];
  const { api, calls, sections } = sourcesRemote({
    "GET /api/v1/setup/adapters": () => jsonReply(200, { max_adapters: 8, adapters: servers }),
    "POST /api/v1/setup/adapters/validate": (body) => jsonReply(200, body.id
      ? { id: body.id, valid: false, status: "unreachable", problem: "server did not respond", lan: false }
      : { valid: true, status: "ok", server_name: "Attic", server_version: "1.41", libraries: ["Films"], lan: false }),
    "POST /api/v1/setup/adapters": (body) => {
      if (body.clear) {
        servers = servers.filter((s) => s.id !== body.id);
        return jsonReply(200, { id: body.id, adapter: null, removed: true, persisted: true });
      }
      servers = [...servers, plexInfo];
      return jsonReply(200, { id: "attic", adapter: plexInfo, removed: false, persisted: true, validated: true });
    },
    "POST /api/v1/setup/adapters/attic/sync": jsonReply(200, { id: "attic", state: "ok", scanned: 512, matched: 498, unmatched: 14, started_at: "2026-12-04T10:00:00Z" }),
  });
  await api.loadSource("servers");
  const jelly = byClass(sections.servers, "source-card")[0];
  assert.equal(byClass(jelly, "status-pill").length, 0, "a healthy server shows counts, not a badge");
  assert.match(byClass(jelly, "source-stat")[0].textContent, /^2,310 items · 2,201 matched$/);
  assert.match(textOf(jelly), /Jellyfin · Emby/);
  assert.match(textOf(jelly), /Version 10\.9\.11 · Libraries: Movies, Shows/);

  // Check on a configured server reports the brain's verdict in place.
  byAction(jelly, "check").dispatch("click");
  await settle();
  const checked = byClass(sections.servers, "source-card")[0];
  assert.deepEqual(calls.find((c) => c.url.endsWith("/validate")).body, { id: "den-jellyfin" });
  assert.equal(byClass(checked, "status-pill")[0].textContent, "Unreachable");
  assert.match(visibleFeedback(checked)[0].text, /server did not respond/);

  const add = api.sourcesView().servers.dom.add;
  add.addBtn.dispatch("click");
  add.kind.buttons.find((b) => b.dataset.value === "plex").dispatch("click");
  assert.equal(add.tokenGroup.hidden, false);
  assert.equal(add.usernameGroup.hidden, true);
  assert.equal(add.check.hidden, false);
  assert.equal(add.token.type, "password");

  // http:// is refused on the phone with the honest host route, before any request.
  add.url.value = "http://192.168.1.20:32400";
  add.token.value = PLEX_TOKEN;
  add.check.dispatch("click");
  await settle();
  assert.equal(calls.filter((c) => c.body?.kind).length, 0);
  assert.match(visibleFeedback(add.feedback)[0].text, /https:\/\/ servers only.*brain host/);
  assert.match(textOf(add.card), /--allow-private-network/);

  add.url.value = "https://plex.example.com";
  add.check.dispatch("click");
  await settle();
  assert.deepEqual(calls.filter((c) => c.url.endsWith("/validate")).at(-1).body, { kind: "plex", url: "https://plex.example.com", token: PLEX_TOKEN });
  assert.match(textOf(add.testSlot), /Found “Attic” Version 1\.41 · Libraries: Films/);
  assert.equal(add.name.value, "Attic");

  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  const save = calls.find((c) => c.method === "POST" && c.url === "/api/v1/setup/adapters" && !c.body.clear);
  assert.deepEqual(save.body, { kind: "plex", url: "https://plex.example.com", validate: true, token: PLEX_TOKEN, name: "Attic" });
  assert.equal(add.token.value, "", "the token leaves the page as soon as the brain has it");
  assert.equal(add.form.hidden, true);
  assert.ok(calls.some((c) => c.url === "/api/v1/setup/adapters/attic/sync"), "a new server imports its titles straight away");
  await settle();
  const attic = byClass(sections.servers, "source-card").find((c) => c.dataset.id === "attic");
  assert.deepEqual(visibleFeedback(attic)[0], { state: "ok", text: "Attic synced 512 scanned · 498 matched · 14 unmatched" });
  for (const section of Object.values(sections)) assert.equal(domStrings(section).includes(PLEX_TOKEN), false);

  byAction(attic, "remove").dispatch("click");
  assert.match(textOf(attic), /Nothing changes on the server/);
  byAction(attic, "confirm-remove").dispatch("click");
  await settle();
  assert.deepEqual(calls.find((c) => c.body?.clear).body, { id: "attic", clear: true });
  assert.deepEqual(byClass(sections.servers, "source-card").map((c) => c.dataset.id), ["den-jellyfin"]);
});

test("Emby signs in through the Jellyfin protocol on save, and a failed sign-in clears the password", async () => {
  const { api, calls } = sourcesRemote({
    "GET /api/v1/setup/adapters": jsonReply(200, { max_adapters: 8, adapters: [] }),
    "POST /api/v1/setup/adapters": jsonReply(422, { code: "VALIDATION_FAILED", error: "adapter check failed: sign-in rejected", hint: "Check the server URL and credentials." }),
  });
  await api.loadSource("servers");
  const add = api.sourcesView().servers.dom.add;
  add.addBtn.dispatch("click");
  add.kind.buttons.find((b) => b.dataset.value === "emby").dispatch("click");
  assert.equal(add.check.hidden, true, "a password can only be checked by signing in, which Save does");
  assert.equal(add.usernameGroup.hidden, false);
  assert.match(add.credHelp.textContent, /never stored\. Emby checks it when you save/);

  add.url.value = "https://emby.example.com";
  add.username.value = "bread";
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(calls.filter((c) => c.method === "POST").length, 0);
  assert.equal(add.password.getAttribute("aria-invalid"), "true");

  add.password.value = "hunter2";
  add.form.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.deepEqual(calls.find((c) => c.method === "POST").body, { kind: "jellyfin", url: "https://emby.example.com", validate: true, username: "bread", password: "hunter2" });
  assert.equal(add.password.value, "");
  assert.equal(add.form.hidden, false);
  assert.match(visibleFeedback(add.feedback)[0].text, /sign-in rejected Check the server URL and credentials\./);

  // The API-key route swaps fields and re-enables Test connection.
  add.tokenToggle.dispatch("click");
  assert.equal(add.tokenGroup.hidden, false);
  assert.equal(add.usernameGroup.hidden, true);
  assert.equal(add.check.hidden, false);
});

test("sync receipts and server pills read plainly", () => {
  const { api } = loadRemoteHelpers();
  assert.deepEqual(plain(api.syncReceiptFeedback({ state: "error", error: "server returned HTTP 500" }, "Den")), { state: "error", message: "server returned HTTP 500", hint: "Check the server, then try Sync now again." });
  const s = (over) => api.readServersResponse({ adapters: [{ ...SERVER_JELLY, ...over }] }).servers[0];
  assert.equal(api.serverPill(s({})), null);
  assert.equal(api.serverPill(s({ enabled: false })).label, "Off");
  assert.equal(api.serverPill(s({ status: "missing" })).label, "Not signed in");
  assert.equal(api.serverPill(s({ status: "invalid" })).tone, "error");
  assert.equal(api.serverCountsLine(s({ item_count: undefined, matched_count: undefined })), null);
});

test("names and paths from the brain render as text, never markup, and the setup sources code never parses HTML", async () => {
  const evil = "<img src=x onerror=alert(1)>";
  const { api, sections } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": jsonReply(200, { libraries: [{ ...LIB_ONLINE, name: evil, path: `/srv/${evil}` }], config_writable: true, os: "linux" }),
    "GET /api/v1/setup/adapters": jsonReply(200, { max_adapters: 8, adapters: [{ ...SERVER_JELLY, name: evil, problem: evil }] }),
    "GET /api/v1/setup/plugins": jsonReply(200, { max_plugins: 32, plugins: [{ ...PLUGIN_OPEN, name: evil, allowed_hosts: [evil] }] }),
  });
  await api.loadSourceSections();
  for (const section of Object.values(sections)) {
    const name = byClass(section, "source-name")[0];
    assert.equal(name.textContent, evil);
    assert.equal(name.children.length, 0);
  }
  const source = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  const start = source.indexOf("/* ---------- Media sources: local libraries");
  const end = source.indexOf("/* ---------- Live Diagnostics & TV Audio Tuning");
  assert.ok(start > 0 && end > start);
  const block = source.slice(start, end);
  assert.doesNotMatch(block, /innerHTML|outerHTML|insertAdjacentHTML|document\.write|console\.(log|info|debug|warn|error)/);
});

test("setup sources styles stay on Nap × Oxblood tokens with 44px targets and no retired colors", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  const start = css.indexOf("/* Media sources: local libraries");
  const end = css.indexOf("/* ---------- Diagnostics tab");
  const block = css.slice(start, end).replace(/\/\*[\s\S]*?\*\//g, "");
  assert.ok(start > 0 && end > start);
  assert.doesNotMatch(block.toLowerCase(), /#8b7cff|#06050c/);
  assert.doesNotMatch(block, /#[0-9a-f]{3,8}\b/i, "colors come from tokens, not raw hexes");
  assert.match(block, /\.source-seg-btn \{[^}]*min-height: 44px/);
  assert.match(block, /\.source-mono \{[^}]*var\(--font-mono\)/);
  assert.match(block, /\.source-seg-btn:focus-visible \{ outline: 2px solid var\(--focus-ring\)/);
});

test("root path / parses pair, setup, and throw intents cleanly without a /remote prefix", () => {
  const { api } = loadRemoteHelpers({ href: "http://velvet.local:7420/" });
  const pair = api.parseLocationIntent("/", "", "#pair=482913");
  assert.equal(pair.pairCode, "482913");
  assert.equal(pair.cleanUrl, "/");
  assert.equal(pair.shouldReplace, true);

  const setup = api.parseLocationIntent("/", "", "#setup?token=abcdef0123456789");
  assert.equal(setup.openSetup, true);
  assert.equal(setup.setupToken, "abcdef0123456789");
  assert.equal(setup.cleanUrl, "/#setup");

  const thrown = api.parseLocationIntent("/", "?throw=https%3A%2F%2Fwww.imdb.com%2Ftitle%2Ftt0133093%2F", "");
  assert.equal(thrown.throwInput, "https://www.imdb.com/title/tt0133093/");
  assert.equal(thrown.cleanUrl, "/");
});

test("Add another phone card prefers clean mDNS URL, toggles to LAN IP, and never shares Tailscale", async () => {
  const requested = [];
  const pairingPayload = {
    brain_name: "Velvet Brain (Linux Host)",
    lan_url: "http://192.168.1.50:7420",
    tailscale_url: "http://100.64.10.20:7420",
    mdns_url: "http://velvet.local:7420",
    remote_url: "http://192.168.1.50:7420/remote",
    pair_code: "482913",
  };
  const remote = loadRemoteHelpers({
    href: "http://100.64.10.20:7420/remote",
    dom: true,
    fetchImpl: async (url) => {
      requested.push(String(url));
      if (String(url) === "/api/v1/pairing") {
        return { ok: true, status: 200, json: async () => pairingPayload };
      }
      if (String(url) === "/health") {
        return { ok: true, status: 200, json: async () => ({ status: "ok", uptime_secs: 90 }) };
      }
      if (String(url).startsWith("/api/v1/pairing/qr.svg")) {
        return { ok: true, status: 200, text: async () => "<svg/>" };
      }
      return { ok: false, status: 404, json: async () => ({ error: "not found" }) };
    },
  });

  const mdnsBtn = remote.elementById("pair-target-mdns");
  const lanBtn = remote.elementById("pair-target-lan");
  mdnsBtn.dataset.pairTarget = "mdns";
  lanBtn.dataset.pairTarget = "lan";

  await remote.api.loadPairing();
  await new Promise((r) => setTimeout(r, 0));

  const card = remote.elementById("pair-add-phone");
  const urlNode = remote.elementById("pair-share-url");
  const qrImg = remote.elementById("pair-qr-img");
  const switcher = remote.elementById("pair-target-switch");

  assert.equal(card.hidden, false);
  assert.equal(switcher.hidden, false);
  assert.equal(mdnsBtn.textContent, "velvet.local");
  assert.equal(urlNode.textContent, "http://velvet.local:7420");
  assert.equal(urlNode.dataset.raw, "http://velvet.local:7420");
  assert.ok(!urlNode.dataset.raw.includes("100.64.10.20"));
  assert.equal(qrImg.src, "/api/v1/pairing/qr.svg?target=mdns");

  // Switch to LAN IP fallback (clean root URL without /remote).
  lanBtn.dispatch("click");
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(urlNode.textContent, "http://192.168.1.50:7420");
  assert.equal(urlNode.dataset.raw, "http://192.168.1.50:7420");
  assert.equal(qrImg.src, "/api/v1/pairing/qr.svg?target=lan");
  assert.ok(requested.includes("/api/v1/pairing/qr.svg?target=mdns"));
  assert.ok(requested.includes("/api/v1/pairing/qr.svg?target=lan"));

  // When mDNS is absent, falls back directly to LAN root URL and hides the toggle.
  const lanOnly = remote.api.resolvePairShare(
    { lan_url: "http://192.168.1.50:7420", remote_url: "http://192.168.1.50:7420/remote", pair_code: "482913" },
    "mdns",
  );
  assert.equal(lanOnly.hasMdns, false);
  assert.equal(lanOnly.target, "lan");
  assert.equal(lanOnly.displayUrl, "http://192.168.1.50:7420");
});

test("Away from home panel renders LAN prep state, Tailscale active state, empty state, and never leaks codes into getvelvet.tv spare link", async () => {
  const requested = [];
  const pairingPayload = {
    brain_name: "Living Room Brain",
    lan_url: "http://192.168.1.50:7420",
    tailscale_url: "http://100.64.10.20:7420",
    tailscale_name_url: "http://home-box.tail9c2a.ts.net:7420",
    mdns_url: "http://velvet.local:7420",
    remote_url: "http://192.168.1.50:7420/remote",
    pair_code: "482913",
  };
  const remote = loadRemoteHelpers({
    href: "http://velvet.local:7420/remote",
    dom: true,
    fetchImpl: async (url) => {
      requested.push(String(url));
      if (String(url) === "/api/v1/pairing") {
        return { ok: true, status: 200, json: async () => pairingPayload };
      }
      if (String(url) === "/health") {
        return { ok: true, status: 200, json: async () => ({ status: "ok", uptime_secs: 90 }) };
      }
      if (String(url).startsWith("/api/v1/pairing/qr.svg")) {
        return { ok: true, status: 200, text: async () => "<svg/>" };
      }
      return { ok: false, status: 404, json: async () => ({ error: "not found" }) };
    },
  });

  await remote.api.loadPairing();
  await new Promise((r) => setTimeout(r, 0));

  assert.equal(remote.elementById("pair-status-title").textContent, "Connected on LAN");
  assert.equal(remote.elementById("pair-away-ready").hidden, false);
  assert.equal(remote.elementById("pair-away-empty").hidden, true);
  assert.equal(remote.elementById("pair-away-url").textContent, "http://100.64.10.20:7420/remote");
  assert.equal(remote.elementById("pair-away-open").hidden, false);
  assert.equal(remote.elementById("pair-away-open").href, "http://100.64.10.20:7420/remote");
  const spareHref = remote.elementById("pair-away-spare").href;
  assert.ok(spareHref.startsWith("https://getvelvet.tv/away#"));
  assert.ok(!spareHref.includes("482913"), "pair code must never appear in getvelvet.tv fragment");
  assert.ok(spareHref.includes("away=http%3A%2F%2F100.64.10.20%3A7420"));

  // Lazy QR: not fetched until the Away panel is opened.
  assert.ok(!requested.includes("/api/v1/pairing/qr.svg?target=tailscale"));
  const awayDetails = remote.elementById("pair-away");
  awayDetails.open = true;
  awayDetails.dispatch("toggle");
  await new Promise((r) => setTimeout(r, 0));
  assert.ok(requested.includes("/api/v1/pairing/qr.svg?target=tailscale"));

  // Empty state when no tailscale_url is present.
  remote.api.renderPairAway({ brain_name: "Home", lan_url: "http://192.168.1.50:7420" });
  assert.equal(remote.elementById("pair-away-ready").hidden, true);
  assert.equal(remote.elementById("pair-away-empty").hidden, false);

  // Viewing over Tailscale switches status title and hides redundant "Open away address" button.
  const awayRemote = loadRemoteHelpers({
    href: "http://100.64.10.20:7420/remote",
    dom: true,
    fetchImpl: async (url) => {
      if (String(url) === "/api/v1/pairing") {
        return { ok: true, status: 200, json: async () => pairingPayload };
      }
      if (String(url) === "/health") {
        return { ok: true, status: 200, json: async () => ({ status: "ok", uptime_secs: 90 }) };
      }
      if (String(url).startsWith("/api/v1/pairing/qr.svg")) {
        return { ok: true, status: 200, text: async () => "<svg/>" };
      }
      return { ok: false, status: 404, json: async () => ({ error: "not found" }) };
    },
  });
  await awayRemote.api.loadPairing();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(awayRemote.elementById("pair-status-title").textContent, "Connected over Tailscale");
  assert.equal(awayRemote.elementById("pair-away-open").hidden, true);
  assert.equal(awayRemote.elementById("pair-share-note").textContent, "These links work at home, on the same Wi-Fi.");
});

test("Saved: Browse Saved section loads All/Movies/Series/Anime, Detail toggles optimistically with rollback, and WS saved_changed syncs live", async () => {
  const posted = [];
  let failNextPost = false;
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url, init = {}) => {
      const path = String(url);
      if (path === "/api/v1/saved" && init.method === "POST") {
        const body = JSON.parse(init.body);
        posted.push(body);
        if (failNextPost) {
          failNextPost = false;
          return jsonReply(500, { error: "boom" });
        }
        return jsonReply(200, {
          ok: true,
          media_id: body.media_id,
          canonical_key: body.media_id,
          saved: body.saved,
          saved_at: body.saved ? "2026-12-05T17:00:00Z" : null,
        });
      }
      if (path.startsWith("/api/v1/feed/saved_all")) {
        return jsonReply(200, {
          feed: "saved_all",
          title: "Saved",
          section: "saved",
          page: 1,
          has_more: false,
          items: [
            { id: "movie:603", kind: "movie", title: "The Matrix", year: 1999, overview: "", saved: true },
            { id: "series:1399", kind: "series", title: "Game of Thrones", year: 2011, overview: "", saved: true },
          ],
        });
      }
      if (path.startsWith("/api/v1/feed/saved_movies")) {
        return jsonReply(200, {
          feed: "saved_movies",
          title: "Saved Movies",
          section: "movies",
          page: 1,
          has_more: false,
          items: [
            { id: "movie:603", kind: "movie", title: "The Matrix", year: 1999, overview: "", saved: true },
          ],
        });
      }
      if (path === "/api/v1/media/movie%3A603") {
        return jsonReply(200, { id: "movie:603", kind: "movie", title: "The Matrix", year: 1999, overview: "Red pill.", saved: true });
      }
      if (path === "/api/v1/media/movie%3A603/connections") {
        return jsonReply(200, []);
      }
      return jsonReply(200, {});
    },
  });

  // Select Saved section in Browse: groups are All / Movies / Series / Anime / Radar and feed loads saved_all.
  remote.api.selectSection("saved", { force: true });
  await new Promise((r) => setTimeout(r, 10));
  const groupLabels = [...remote.elementById("shelf-groups").children].map((n) => n.textContent);
  assert.deepEqual(groupLabels, ["All", "Movies", "Series", "Anime", "Radar"]);
  const grid = remote.elementById("browse-grid");
  assert.equal(grid.children.length, 2);

  // Open Title Detail on The Matrix -> Save button shows Saved.
  remote.api.openTitle({ mediaId: "movie:603", kind: "movie", title: "The Matrix", year: 1999, saved: true, genres: [] });
  await new Promise((r) => setTimeout(r, 10));
  const saveBtn = remote.elementById("title-saved");
  assert.equal(saveBtn.hidden, false);
  assert.equal(saveBtn.dataset.saved, "true");
  assert.equal(remote.elementById("title-saved-label").textContent, "Saved");

  // Click Save -> unsave optimistically, POST /api/v1/saved, and splice tile out of saved_all grid.
  saveBtn.dispatch("click");
  assert.equal(saveBtn.dataset.saved, "false");
  assert.equal(remote.elementById("title-saved-label").textContent, "Save");
  assert.equal(grid.children.length, 1);
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(posted.length, 1);
  assert.equal(posted[0].media_id, "movie:603");
  assert.equal(posted[0].saved, false);

  // Failed re-save rolls back cleanly.
  failNextPost = true;
  saveBtn.dispatch("click");
  assert.equal(saveBtn.dataset.saved, "true");
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(saveBtn.dataset.saved, "false");

  // Cross-screen WS `saved_changed` updates open Detail and removes matching tile from saved_all.
  await remote.api.connect();
  remote.socket.receive({ type: "saved_changed", media_id: "movie:603", canonical_key: "movie:603", saved: true });
  assert.equal(saveBtn.dataset.saved, "true");
  remote.socket.receive({ type: "saved_changed", media_id: "series:1399", canonical_key: "show:1399", saved: false });
  assert.equal([...grid.children].some((li) => li.dataset.id === "series:1399"), false);
});

test("Title Detail action row wraps cleanly without crushing icon+label buttons", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.title-actions\s*\{[^}]*display:\s*flex;[^}]*flex-wrap:\s*wrap;/s);
  assert.match(css, /\.title-actions\s*>\s*button\s*\{[^}]*flex:\s*1 1 auto;[^}]*overflow:\s*hidden;/s);
  assert.doesNotMatch(css, /\.title-(?:sources|watched|saved)\s*\{[^}]*flex:\s*1 1 0;/);
});

test("Appearance felt color picker persists choice, stays steady with Adaptive off, and adapts when enabled", async () => {
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  for (const dye of ["oxblood", "bottle", "ochre", "rust", "teal"]) {
    assert.ok(html.includes(`data-felt="${dye}"`), `missing felt swatch ${dye} in index.html`);
  }

  const routes = catchRoutes({
    "GET /api/v1/media/movie%3A603": () => [200, {
      id: "movie:603",
      title: "The Matrix",
      poster_path: null,
      palette: { focus_rgb: [40, 152, 92] }, // emerald -> bottle
    }],
    "GET /api/v1/media/movie%3A1": () => [200, {
      id: "movie:1",
      title: "Neutral Film",
      poster_path: null,
      palette: { focus_rgb: [128, 128, 128] }, // neutral -> fallback to chosen defaultFelt
    }],
  });
  const { remote } = watchRemote(routes);
  const { api } = remote;
  await api.connect();

  // Defaults to Velvet Oxblood with Adaptive color off (matching TV).
  assert.equal(api.dyeView.defaultFelt, "oxblood");
  assert.equal(api.dyeView.adaptiveColor, false);
  assert.equal(api.dyeView.dye, "oxblood");
  assert.equal(remote.sandbox.document.documentElement.dataset.dye, "oxblood");

  // Choosing Deep Teal updates document dye immediately and persists to localStorage.
  api.setDefaultFelt("teal");
  assert.equal(api.dyeView.defaultFelt, "teal");
  assert.equal(api.dyeView.dye, "teal");
  assert.equal(remote.sandbox.document.documentElement.dataset.dye, "teal");
  assert.equal(remote.sandbox.localStorage.getItem("velvet.felt"), "teal");
  assert.match(remote.elementById("pref-felt-desc").textContent, /Deep Teal/);

  // While Adaptive color is off, playing a chromatic green film keeps the user's chosen Deep Teal.
  remote.socket.receive({
    type: "device_list",
    devices: [{ ...TV, now_playing: { ...PLAYING, media_id: "movie:603", title: "The Matrix" } }],
  });
  await settle();
  assert.equal(api.dyeView.dye, "teal");

  // Enabling Adaptive color shifts to the playing film's Bottle Green swatch.
  api.setAdaptiveColor(true);
  assert.equal(api.dyeView.adaptiveColor, true);
  assert.equal(remote.sandbox.localStorage.getItem("velvet.adaptiveColor"), "true");
  assert.equal(api.dyeView.dye, "bottle");
  assert.equal(remote.sandbox.document.documentElement.dataset.dye, "bottle");

  // Neutral poster art falls back to the user's chosen Deep Teal (never hardcoded Oxblood).
  remote.socket.receive({
    type: "device_list",
    devices: [{ ...TV, now_playing: { ...PLAYING, media_id: "movie:1", title: "Neutral Film" } }],
  });
  await settle();
  assert.equal(api.dyeView.dye, "teal");

  // Going idle also returns to Deep Teal.
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null }] });
  await settle();
  assert.equal(api.dyeView.dye, "teal");
});

test("D5-01: Watch Here online subtitle search sends SubtitleSearchRequest, parses SRT commas, and leaves #watch-subs enabled", async () => {
  const plain = (v) => JSON.parse(JSON.stringify(v));
  const subtitleBodies = [];
  const noSubsSession = {
    ...SESSION,
    sid: "s1",
    media_id: "series:95396",
    season: 1,
    episode: 2,
    preferred_subtitle_lang: "es",
    subtitles: [],
  };
  const routes = catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: noSubsSession }],
    "GET /api/v1/watch/s1": () => [200, noSubsSession],
    "POST /api/v1/subtitles/search": (body) => {
      subtitleBodies.push(body);
      return [200, {
        elapsed_ms: 12,
        subtitles: [{
          id: "os-1",
          provider: "OpenSubtitles",
          language: "es",
          language_name: "Spanish",
          label: "Español (OpenSubtitles)",
          format: "srt",
          mime_type: "application/x-subrip",
          url: "/api/v1/subtitles/file/ticket-es.srt",
          hearing_impaired: false,
          forced: false,
          sync_id: "sync-42",
        }],
      }];
    },
    "GET /api/v1/media/al%3A999": () => [200, {
      id: "al:999",
      kind: "anime",
      ids: { imdb: "tt1234567", tmdb: 55555, trakt: null },
      title: "Frieren",
    }],
  });

  const { remote } = await caught(routes, { dom: true });
  const { api } = remote;

  // SRT comma timestamps, whitespace-only blank lines, compact arrows, NOTE/STYLE/REGION, line clamping, and ASS/SSA parse cleanly.
  assert.equal(api.parseVttTimestamp("00:01:23,456"), 83.456);
  assert.equal(api.parseVttTimestamp("01:02:03,005"), 3723.005);
  const parsedSrt = api.parseWebVtt("\uFEFF1\r\n00:01:23,456 --> 00:01:26,789\r\nHello SRT\r\n   \t \r\n2\r\n00:02:00,000-->00:02:02,500\r\nCompact arrow\r\n");
  assert.equal(parsedSrt.cues.length, 2);
  assert.equal(parsedSrt.cues[0].start, 83.456);
  assert.equal(parsedSrt.cues[0].end, 86.789);
  assert.equal(parsedSrt.cues[0].text, "Hello SRT");
  assert.equal(parsedSrt.cues[1].start, 120);
  assert.equal(parsedSrt.cues[1].end, 122.5);
  assert.equal(parsedSrt.cues[1].text, "Compact arrow");

  // NOTE/STYLE/REGION blocks are skipped (while NOTE velvet metadata is kept), and out-of-range line:110% is clamped.
  const parsedVtt = api.parseWebVtt([
    "WEBVTT",
    "",
    "NOTE velvet from=0 until=60 complete=1",
    "00:00:01.000 --> 00:00:02.000",
    "Should not become a cue",
    "",
    "STYLE",
    "::cue { color: white; /* 00:00:01.000 --> 00:00:02.000 */ }",
    "",
    "REGION",
    "id:r1",
    "",
    "00:00:05.000 --> 00:00:08.000 line:110% align:center",
    "Clamped cue",
  ].join("\n"));
  assert.deepEqual(plain(parsedVtt.note), { from: 0, until: 60, complete: true });
  assert.equal(parsedVtt.cues.length, 1);
  assert.equal(parsedVtt.cues[0].text, "Clamped cue");
  assert.equal(parsedVtt.cues[0].line.value, 100);

  // makeVttCue guards throwing browser setters so one bad cue never aborts the track.
  const prevCue = remote.sandbox.VTTCue;
  remote.sandbox.VTTCue = class {
    constructor(s, e, t) { this.startTime = s; this.endTime = e; this.text = t; }
    set line(_v) { throw new Error("IndexSizeError"); }
    set align(_v) { throw new Error("TypeError"); }
  };
  try {
    const safeCue = api.makeVttCue({ start: 1, end: 4, line: { value: 110, pct: true }, align: "center", text: "Still renders" }, 0);
    assert.equal(safeCue.text, "Still renders");
  } finally {
    remote.sandbox.VTTCue = prevCue;
  }

  // ASS/SSA Dialogue parsing strips override tags, converts \N/\n/\h, preserves commas, and skips vector drawings.
  const parsedAss = api.parseWebVtt([
    "[Script Info]",
    "Title: Test Anime",
    "",
    "[Events]",
    "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    "Dialogue: 0,0:00:10.50,0:00:14.25,Default,,0,0,0,,{\\an8\\i1}Hello, world!\\NSecond\\hline",
    "Dialogue: 0,0:00:15.00,0:00:16.00,Signs,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100",
    "Dialogue: 0,0:00:20.00,0:00:22.00,Default,,0,0,0,,Line 1\\nLine 2",
  ].join("\n"));
  assert.equal(parsedAss.cues.length, 2);
  assert.equal(parsedAss.cues[0].start, 10.5);
  assert.equal(parsedAss.cues[0].end, 14.25);
  assert.equal(parsedAss.cues[0].text, "Hello, world!\nSecond line");
  assert.equal(parsedAss.cues[1].text, "Line 1\nLine 2");

  // cuesToWebVtt produces valid WebVTT for the <track> fallback path.
  const vttOut = api.cuesToWebVtt(parsedAss.cues, 0);
  assert.match(vttOut, /^WEBVTT\n\n00:00:10\.500 --> 00:00:14\.250\nHello, world!\nSecond line/);

  // SubtitleSearchRequest builder handles movies, series, and IMDb IDs cleanly.
  assert.deepEqual(
    plain(api.subtitleSearchRequestFor({ media_id: "movie:603", season: 1, episode: 1 }, "en")),
    { kind: "movie", tmdb_id: 603, languages: ["en"] },
  );
  assert.deepEqual(
    plain(api.subtitleSearchRequestFor({ media_id: "series:tt0903747", season: 2, episode: 4 }, "fr")),
    { kind: "series", imdb_id: "tt0903747", season: 2, episode: 4, languages: ["fr"] },
  );

  // With 0 embedded subtitles, #watch-subs stays enabled because online search is available.
  const subsChip = remote.elementById("watch-subs");
  assert.notEqual(subsChip.getAttribute("aria-disabled"), "true", "#watch-subs must not be aria-disabled when online search is available");

  // Clicking Find online subtitles sends valid SubtitleSearchRequest (kind + tmdb_id + season + episode + languages).
  await api.searchOnlineSubtitles();
  assert.equal(subtitleBodies.length, 1);
  assert.deepEqual(plain(subtitleBodies[0]), {
    kind: "series",
    tmdb_id: 95396,
    season: 1,
    episode: 2,
    languages: ["es"],
  });
  assert.equal(api.watchState.session.subtitles.length, 1);
  assert.equal(api.watchState.session.subtitles[0].vtt_url, "/api/v1/subtitles/file/ticket-es.srt?sync=sync-42");
  assert.equal(api.watchState.session.subtitles[0].detail, "OpenSubtitles");

  // Native AniList media_id falls back to /api/v1/media/{id} to resolve imdb_id/tmdb_id.
  api.watchState.session.media_id = "al:999";
  api.watchState.session.season = 1;
  api.watchState.session.episode = 3;
  await api.searchOnlineSubtitles();
  assert.equal(subtitleBodies.length, 2);
  assert.deepEqual(plain(subtitleBodies[1]), {
    kind: "anime",
    imdb_id: "tt1234567",
    tmdb_id: 55555,
    season: 1,
    episode: 3,
    languages: ["es"],
  });
  remote.elementById("watch-stop").dispatch("click");

  // Fallback <track> path (no addTextTrack/VTTCue) converts non-VTT SRT/ASS to a WEBVTT Blob URL.
  const blobContents = [];
  const trackNoSubs = {
    ...SESSION,
    sid: "s1",
    subtitles: [{ id: 7, label: "Anime ASS", lang: "en", format: "ass", vtt_url: "/api/v1/subtitles/file/anime.ass" }],
    auto_subtitle: 7,
  };
  const fallback = await caught(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: trackNoSubs }],
    "GET /api/v1/watch/s1": () => [200, trackNoSubs],
    "GET /api/v1/subtitles/file/anime.ass": () => [200, "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.50,Default,,0,0,0,,{\\i1}Sub line"],
  }), {
    dom: true,
    globals: {
      Blob: class { constructor(parts, opts) { this.parts = parts; this.type = opts?.type; } },
      URL: Object.assign(URL, {
        createObjectURL(blob) { blobContents.push(blob); return "blob:vtt-converted"; },
        revokeObjectURL() {},
      }),
    },
  });
  await settle();
  assert.equal(blobContents.length, 1);
  assert.equal(blobContents[0].type, "text/vtt");
  assert.match(blobContents[0].parts[0], /^WEBVTT\n\n00:00:01\.000 --> 00:00:03\.500\nSub line/);
  assert.equal(fallback.remote.api.watchState.activeTrackEl.src, "blob:vtt-converted");
  fallback.remote.elementById("watch-stop").dispatch("click");
});

test("V5-01: Settings setup token gate 'Use 6-digit Phone Pairing' opens pairing sheet without ReferenceError and keeps manual entry open", async () => {
  const { remote } = watchRemote(catchRoutes({
    "GET /api/v1/pairing": () => [200, { brain_name: "Home Brain", lan_url: "http://192.168.1.5:7420", pair_code: "654321" }],
    "GET /health": () => [200, { ok: true }],
  }), { dom: true });
  const setupSheet = remote.elementById("setup-sheet");
  const pairingSheet = remote.elementById("pairing-sheet");
  setupSheet.showModal();
  assert.equal(setupSheet.open, true);

  assert.doesNotThrow(() => {
    remote.elementById("setup-open-pairing").dispatch("click");
  });
  await settle();
  assert.equal(setupSheet.open, false);
  assert.equal(pairingSheet.open, true);
  assert.equal(remote.elementById("pair-manual").open, true, "loadPairing resolving with a pair_code must not snap manual entry shut");
});

test("D5-05: Watch Here MediaSession uses full-title coordinates across duration, position, and seekto", async () => {
  const positionStates = [];
  const actionHandlers = {};
  const eventSession = {
    ...SESSION,
    sid: "s1",
    lane: "direct",
    playlist: "event",
    start_secs: 1200,
    duration_secs: 5400,
    offset_secs: 1200,
    subtitles: [],
  };
  const { remote, video } = await caught(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", command_id: "c1", state: "confirmed", watch: eventSession }],
    "GET /api/v1/watch/s1": () => [200, eventSession],
  }), {
    dom: true,
    navigator: {
      mediaSession: {
        playbackState: "none",
        metadata: null,
        setPositionState(state) { positionStates.push(state); },
        setActionHandler(action, fn) { actionHandlers[action] = fn; },
      },
    },
  });

  remote.api.watchState.pendingSeek = null;
  video.currentTime = 300; // title time = 1200 + 300 = 1500
  video.seekable = { length: 1, start: () => 0, end: () => 2000 };

  positionStates.length = 0;
  try {
    video.dispatch("playing");
    remote.api.renderWatchTimes();
    assert.ok(positionStates.length >= 2);
    for (const state of positionStates) {
      assert.equal(state.duration, 5400, "MediaSession duration must be full-title duration");
      assert.equal(state.position, 1500, "MediaSession position must be full-title position");
    }

    // Lockscreen seekto passes full-title time 1800 -> media target must be 600 (1800 - 1200), never 3000.
    assert.equal(typeof actionHandlers.seekto, "function");
    actionHandlers.seekto({ seekTime: 1800 });
    assert.equal(video.currentTime, 600);

    // Paused state also syncs full-title position, and clearMediaSession clears position state.
    positionStates.length = 0;
    remote.api.setMediaSessionPlaybackState("paused");
    assert.equal(positionStates.length, 1);
    assert.equal(positionStates[0].duration, 5400);
    assert.equal(positionStates[0].position, 1800);

    positionStates.length = 0;
    remote.api.clearMediaSession();
    assert.equal(positionStates.length, 1);
    assert.equal(positionStates[0], undefined, "clearMediaSession resets position state");
  } finally {
    remote.elementById("watch-stop").dispatch("click");
  }
});

test("D5-06: Stale velvet.token 401 clears token, prompts re-pairing on auth Brain, and reconnects cleanly on open LAN", async () => {
  // 1) Auth-enabled Brain (pair_code redacted): clears stale token, opens pairing sheet, stops WS loop.
  let ticketCalls = 0;
  let wsConstructed = 0;
  const authRemote = loadRemoteHelpers({
    dom: true,
    preset: { "velvet.token": "revoked-token" },
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/ws/ticket") {
        ticketCalls += 1;
        return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
      }
      if (path === "/api/v1/pairing") {
        return jsonReply(200, { brain_name: "Locked Brain", lan_url: "http://192.168.1.5:7420", pair_code: "" });
      }
      if (path === "/health") return jsonReply(200, { ok: true });
      if (path === "/api/v1/setup/status") {
        return jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "setup token required" });
      }
      return jsonReply(200, {});
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        constructor() { wsConstructed += 1; }
        addEventListener() {}
        close() {}
      },
    },
  });

  await authRemote.api.connect();
  await settle();
  assert.equal(ticketCalls, 1);
  assert.equal(wsConstructed, 0, "must not open WS or loop when auth Brain rejects stale token");
  assert.equal(authRemote.api.authToken, null);
  assert.equal(authRemote.storage.get("velvet.token"), undefined);
  assert.equal(authRemote.elementById("link-state").dataset.state, "pairing");
  assert.equal(authRemote.elementById("pairing-sheet").open, true);
  assert.equal(authRemote.elementById("pair-manual").open, true);
  assert.equal(authRemote.elementById("pair-status").hidden, true, "must not claim 'This phone is paired'");

  // 2) Open-LAN Brain (pair_code present): clears stale token and connects WS directly without ?ticket=.
  const wsUrls = [];
  const openRemote = loadRemoteHelpers({
    dom: true,
    preset: { "velvet.token": "stale-open-lan-token" },
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/ws/ticket") {
        return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
      }
      if (path === "/api/v1/pairing") {
        return jsonReply(200, { brain_name: "Open Brain", lan_url: "http://192.168.1.5:7420", pair_code: "123456" });
      }
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, {});
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        constructor(u) { wsUrls.push(String(u)); this.readyState = 1; }
        addEventListener() {}
        close() {}
      },
    },
  });

  await openRemote.api.connect();
  await settle();
  assert.equal(openRemote.api.authToken, null);
  assert.equal(openRemote.storage.get("velvet.token"), undefined);
  assert.equal(wsUrls.length, 1);
  assert.equal(new URL(wsUrls[0]).searchParams.has("ticket"), false, "open-LAN reconnect must omit stale ticket");
  await openRemote.api.loadPairing();
  assert.equal(openRemote.elementById("pair-status-title").textContent, "Connected on LAN");

  // 3) SETUP_TOKEN_REQUIRED 401 on HTTP must NOT clear a valid bearer token, whereas bearer 401 DOES.
  const httpRemote = loadRemoteHelpers({
    dom: true,
    preset: { "velvet.token": "live-bearer" },
    fetchImpl: async (url) => {
      if (String(url) === "/api/v1/admin-only") return jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "setup token required" });
      if (String(url) === "/api/v1/bearer-only") return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
      if (String(url) === "/api/v1/pairing") return jsonReply(200, { brain_name: "Brain", pair_code: "" });
      return jsonReply(200, {});
    },
  });
  await assert.rejects(() => httpRemote.api.getJson("/api/v1/admin-only"));
  assert.equal(httpRemote.api.authToken, "live-bearer", "SETUP_TOKEN_REQUIRED must not wipe bearer token");
  await assert.rejects(() => httpRemote.api.getJson("/api/v1/bearer-only"));
  assert.equal(httpRemote.api.authToken, null, "bearer 401 must clear stale bearer token");
  assert.equal(httpRemote.storage.get("velvet.token"), undefined);

  // 4) In-flight connect() awaiting /api/v1/ws/ticket is aborted when an HTTP 401 triggers promptRepairing().
  let releaseTicket;
  let ticketAborted = false;
  let raceWsCount = 0;
  const raceRemote = loadRemoteHelpers({
    dom: true,
    preset: { "velvet.token": "race-token" },
    fetchImpl: (url, init = {}) => {
      const path = String(url);
      if (path === "/api/v1/ws/ticket") {
        return new Promise((resolve) => {
          init.signal?.addEventListener("abort", () => { ticketAborted = true; });
          releaseTicket = () => resolve(jsonReply(200, { ticket: "stale-ticket" }));
        });
      }
      if (path === "/api/v1/bearer-only") return Promise.resolve(jsonReply(401, { code: "UNAUTHORIZED", error: "revoked" }));
      if (path === "/api/v1/pairing") return Promise.resolve(jsonReply(200, { brain_name: "Locked", pair_code: "" }));
      if (path === "/health") return Promise.resolve(jsonReply(200, { ok: true }));
      return Promise.resolve(jsonReply(200, {}));
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        constructor() { raceWsCount += 1; }
        addEventListener() {}
        close() {}
      },
    },
  });
  const pendingConnect = raceRemote.api.connect();
  await assert.rejects(() => raceRemote.api.getJson("/api/v1/bearer-only"));
  await settle();
  assert.equal(ticketAborted, true, "promptRepairing must abort an in-flight /api/v1/ws/ticket connect");
  releaseTicket?.();
  await pendingConnect;
  assert.equal(raceWsCount, 0, "aborted in-flight connect must never open WebSocket after re-pair prompt");
});

test("D5-07: Settings Preferences TV Audio Output hydrates from device_list, survives mid-POST WS rebuild, and merges live TVs", async () => {
  const plain = (v) => JSON.parse(JSON.stringify(v));
  const profilePosts = [];
  let resolvePost;
  let failPost = false;
  const { remote } = watchRemote(catchRoutes({
    [`POST /api/v1/devices/${TV.device_id}/profile`]: (body) => new Promise((resolve) => {
      profilePosts.push(body);
      resolvePost = () => resolve(failPost ? [500, { error: "boom" }] : [200, { audio_output: body.audio_output }]);
    }),
    "GET /api/v1/diagnostics": () => [200, {
      brain_name: "Brain",
      devices: [
        { ...TV, profile: { audio_output: "optical_spdif" } },
        { device_id: "tv-offline", name: "Guest Room", model: "FireTV", online: false, profile: { audio_output: "stereo_pcm" } },
      ],
    }],
  }), { dom: true });
  const { api } = remote;
  await api.connect();

  // Deliver device_list with profile.audio_output (never visiting Diagnostics first).
  remote.socket.receive({
    type: "device_list",
    devices: [{
      ...TV,
      profile: { audio_output: "hdmi_earc" },
    }],
  });
  await settle();

  api.openSetupSheet("prefs");
  await settle();

  const radios = () => {
    const card = remote.elementById("prefs-tv-audio-list").children[0];
    const segment = card?.children?.find((c) => c.getAttribute("role") === "radiogroup");
    return segment ? segment.children : [];
  };
  const checkedValue = () => radios().find((b) => b.getAttribute("aria-checked") === "true")?.dataset.audioOutput ?? null;

  assert.equal(remote.elementById("prefs-tv-audio-section").hidden, false);
  assert.equal(checkedValue(), "hdmi_earc", "current audio output must render checked immediately without Diagnostics");

  // Click Optical S/PDIF -> Brain broadcasts device_list BEFORE POST returns HTTP 200.
  const opticalBtn = radios().find((b) => b.dataset.audioOutput === "optical_spdif");
  assert.ok(opticalBtn);
  opticalBtn.dispatch("click");
  remote.socket.receive({
    type: "device_list",
    devices: [{
      ...TV,
      profile: { audio_output: "optical_spdif" },
    }],
  });
  // During in-flight POST, rebuilt radios are disabled.
  assert.equal(radios().every((b) => b.disabled === true), true);

  // Now POST resolves -> detached segment triggers re-render so live radios are re-enabled!
  resolvePost();
  await settle();
  assert.deepEqual(plain(profilePosts), [{ audio_output: "optical_spdif" }]);
  assert.equal(checkedValue(), "optical_spdif");
  assert.equal(radios().every((b) => b.disabled === false), true, "radios must not remain stuck disabled after mid-POST WS rebuild");

  // Same race on POST error path: radios re-enable and revert cleanly.
  failPost = true;
  radios().find((b) => b.dataset.audioOutput === "stereo_pcm").dispatch("click");
  remote.socket.receive({
    type: "device_list",
    devices: [{ ...TV, profile: { audio_output: "optical_spdif" } }],
  });
  resolvePost();
  await settle();
  assert.equal(radios().every((b) => b.disabled === false), true, "radios must re-enable after mid-POST WS rebuild on error");
  assert.equal(checkedValue(), "optical_spdif");

  // Visit Diagnostics (hydrates diagnosticsData), then receive a new live TV via WS device_list:
  // Preferences merges live devices (so the new TV appears and stays live even after Diagnostics loaded).
  api.setActiveSetupTab("diagnostics", { load: true });
  await settle();
  remote.socket.receive({
    type: "device_list",
    devices: [
      { ...TV, profile: { audio_output: "optical_spdif" } },
      { device_id: "tv-bedroom", name: "Bedroom", model: "AppleTV", online: true, profile: { audio_output: "stereo_pcm" } },
    ],
  });
  await settle();
  api.setActiveSetupTab("prefs", { load: false });
  api.renderPreferences();
  const cardIds = remote.elementById("prefs-tv-audio-list").children.map((c) => c.children[0].children[0].textContent);
  assert.ok(cardIds.includes("Bedroom"), "newly connected TV must appear in Preferences even after Diagnostics loaded");
});

test("saving the last playback addon completes setup and relocks without reporting a rejected link", async () => {
  let saved = false;
  const addon = { id: "aio", name: "AIOStreams", playback_links: true, status: "ok" };
  const { api, remote, calls } = sourcesRemote({
    "GET /api/v1/setup/status": () => jsonReply(200, {
      needs_setup: !saved,
      setup_token_required: saved,
      setup_unlocked: !saved,
      playback_addon_configured: saved,
      slots: [{ slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true }],
    }),
    "GET /api/v1/setup/addons": () => saved
      ? jsonReply(401, { code: "SETUP_TOKEN_INVALID" })
      : jsonReply(200, { addons: [] }),
    "POST /api/v1/setup/addons": () => {
      saved = true;
      return jsonReply(200, { addon, persisted: true, validated: true });
    },
  }, { token: "a".repeat(64) });
  api.openSetupSheet("setup");
  await settle();
  assert.equal(api.setupView.unlocked, true);
  const groups = remote.elementById("setup-groups");
  const section = findAll(groups, (node) => node.id === "addon-section")[0];
  findAll(section, (node) => node.textContent === "Add addon")[0].dispatch("click");
  const input = findAll(section, (node) => node.id === "addon-url")[0];
  input.value = "https://example.invalid/manifest.json";
  byClass(section, "secret-form")[0].dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(saved, true);
  assert.equal(input.value, "");
  assert.equal(api.setupView.status.needs_setup, false);
  assert.equal(api.setupView.unlocked, false);
  assert.equal(remote.elementById("setup-token-gate").hidden, false);
  assert.equal(remote.elementById("setup-token-error").hidden, true);
  assert.equal(calls.filter((c) => c.method === "GET" && c.url === "/api/v1/setup/addons").length, 1);
});

test("Diagnostics shows only the latest known addon link result and keeps playback separate from catalog setup", async () => {
  const { remote, api, calls } = sourcesRemote({
    "GET /api/v1/diagnostics": () => jsonReply(200, {
      brain_name: "Living Room Brain", needs_setup: true, builtin_scrapers: false,
      slots: [{ role: "catalog", slot: "tmdb", configured: false }],
      addons: [
        { id: "aio", playback_links: true, recent_plays: [
          { code: "ADDON_RATE_LIMITED", age_secs: 123, message: "private upstream text" },
          { code: "ADDON_ACCOUNT", age_secs: 500 },
        ] },
        { id: "other", recent_plays: [{ code: "RESOLVED", age_secs: 0 }] },
        { id: "unknown", recent_plays: [{ code: "private upstream text", age_secs: 1 }] },
        { id: "bad-age", recent_plays: [{ code: "ADDON_ACCOUNT", age_secs: "private upstream text" }] },
        { id: "old" },
      ],
    }),
  });
  api.setActiveSetupTab("diagnostics", { load: true });
  await settle();
  const text = textOf(remote.elementById("diag-content"));
  assert.match(text, /ADDON_RATE_LIMITED · 2m ago\. Wait a few minutes/);
  assert.match(text, /Video link resolved just now/);
  assert.match(text, /Add a TMDb key/);
  assert.doesNotMatch(text, /ADDON_ACCOUNT|private upstream|playback provider|Debrid provider/);
  assert.equal(calls.filter((call) => call.url.includes("probe")).length, 0);
});

test("Diagnostics renders Media servers card with Needs attention pill, Degraded status, adapter next steps, and plain-text escaping", async () => {
  const evilName = "<img src=x onerror=alert(1)>";
  const evilProblem = "adapter response exceeded size cap <script>alert(1)</script>";
  const { remote, api } = sourcesRemote({
    "GET /api/v1/diagnostics": () => jsonReply(200, {
      brain_name: "Living Room Brain",
      needs_setup: false,
      slots: [{ slot: "tmdb", label: "TMDb", role: "catalog", configured: true, status: "ok" }],
      plugins: [],
      devices: [],
      adapters: [
        {
          ...SERVER_JELLY,
          id: "den-jellyfin",
          kind: "jellyfin",
          name: "Den",
          origin: "http://192.168.1.20:8096",
          enabled: true,
          status: "invalid",
          problem: "adapter response exceeded size cap",
        },
        {
          ...SERVER_JELLY,
          id: "untrusted-jf",
          kind: "jellyfin",
          name: evilName,
          origin: "https://jf.example.com",
          enabled: true,
          status: "invalid",
          problem: evilProblem,
        },
      ],
    }),
  });

  api.setActiveSetupTab("diagnostics", { load: true });
  await settle();

  const diag = remote.elementById("diag-content");
  const cards = byClass(diag, "diag-card");
  const cardByTitle = (title) => cards.find((c) => byClass(c, "diag-card-title")[0]?.textContent === title);

  // Overall status becomes Degraded (tab badge + Brain summary pill).
  const summaryCard = cardByTitle("Living Room Brain");
  assert.ok(summaryCard, "summary card should render");
  const overallPill = byClass(summaryCard, "status-pill")[0];
  assert.equal(overallPill.textContent, "Degraded");
  assert.equal(overallPill.dataset.tone, "warn");
  assert.equal(remote.elementById("tab-diag-badge").hidden, false);
  assert.equal(remote.elementById("tab-diag-badge").textContent, "Degraded");

  // Next steps surface the adapter problem rather than claiming it could not be reached.
  const stepsCard = cardByTitle("Next steps");
  assert.ok(stepsCard, "Next steps card should render for invalid adapter");
  const stepItems = byClass(stepsCard, "next-steps-list")[0].children;
  const stepTexts = stepItems.map((li) => li.textContent);
  assert.ok(stepTexts.includes("Den: adapter response exceeded size cap."));
  assert.ok(stepTexts.includes(`${evilName}: ${evilProblem}.`));
  assert.equal(stepTexts.some((t) => /could not be reached/i.test(t)), false);
  for (const li of stepItems) assert.equal(li.children.length, 0, "next step items must render strictly as text");

  // Media servers card renders with Needs attention pill (not Unreachable), problem text, and plain-text escaping.
  const srvCard = cardByTitle("Media servers");
  assert.ok(srvCard, "Media servers card should render when d.adapters is non-empty");
  const rows = byClass(srvCard, "diag-row");
  assert.equal(rows.length, 2);

  const [denRow, evilRow] = rows;
  const denPill = byClass(denRow, "status-pill")[0];
  assert.equal(denPill.textContent, "Needs attention");
  assert.notEqual(denPill.textContent, "Unreachable");
  assert.equal(denPill.dataset.tone, "error");
  assert.equal(byClass(denRow, "diag-row-hint")[0].textContent, "adapter response exceeded size cap");

  const evilNameNode = byClass(evilRow, "diag-row-name")[0];
  const evilHintNode = byClass(evilRow, "diag-row-hint")[0];
  assert.equal(evilNameNode.textContent, evilName);
  assert.equal(evilNameNode.children.length, 0, "untrusted HTML in adapter name must stay plain text");
  assert.equal(evilHintNode.textContent, evilProblem);
  assert.equal(evilHintNode.children.length, 0, "untrusted HTML in adapter problem must stay plain text");
});

test("Diagnostics omits Media servers card when adapters is empty or absent", async () => {
  for (const adaptersField of [[], undefined]) {
    const payload = {
      brain_name: "Quiet Brain",
      needs_setup: false,
      slots: [{ slot: "tmdb", label: "TMDb", role: "catalog", configured: true, status: "ok" }],
      plugins: [],
      devices: [],
    };
    if (adaptersField !== undefined) payload.adapters = adaptersField;

    const { remote, api } = sourcesRemote({
      "GET /api/v1/diagnostics": () => jsonReply(200, payload),
    });
    api.setActiveSetupTab("diagnostics", { load: true });
    await settle();

    const diag = remote.elementById("diag-content");
    const titles = byClass(diag, "diag-card-title").map((n) => n.textContent);
    assert.equal(titles.includes("Media servers"), false, `Media servers card must be omitted for adapters=${JSON.stringify(adaptersField)}`);
    const summaryPill = byClass(byClass(diag, "diag-card")[0], "status-pill")[0];
    assert.equal(summaryPill.textContent, "Healthy");
  }
});

test("Media Server test feedback shows safety/format limit hint for size cap failures", async () => {
  let validateReply = { valid: false, status: "invalid", problem: "adapter response exceeded size cap", lan: false };
  const { api } = sourcesRemote({
    "GET /api/v1/setup/adapters": () => jsonReply(200, { max_adapters: 8, adapters: [] }),
    "POST /api/v1/setup/adapters/validate": () => jsonReply(200, validateReply),
  });

  await api.loadSource("servers");
  const add = api.sourcesView().servers.dom.add;
  add.addBtn.dispatch("click");
  // Switch Jellyfin to API key mode so Test connection is enabled.
  add.tokenToggle.dispatch("click");
  add.url.value = "https://jf.example.com";
  add.token.value = "api-key-test";

  add.check.dispatch("click");
  await settle();
  assert.equal(add.testSlot.hidden, false);
  const capHint = byClass(add.testSlot, "slot-feedback-hint")[0]?.textContent || "";
  const capFull = textOf(add.testSlot);
  assert.match(capFull, /adapter response exceeded size cap/);
  assert.match(capHint, /safety or format limit/i);
  assert.doesNotMatch(capFull, /Check the link and sign-in/i);
  assert.doesNotMatch(capFull, /reachable/i);

  // Contrasting cases: credential error still points at link/sign-in; unreachable points at reachability.
  validateReply = { valid: false, status: "invalid", problem: "adapter rejected credentials", lan: false };
  add.check.dispatch("click");
  await settle();
  assert.match(byClass(add.testSlot, "slot-feedback-hint")[0]?.textContent || "", /Check the link and sign-in\./);

  validateReply = { valid: false, status: "unreachable", problem: "adapter request timed out", lan: false };
  add.check.dispatch("click");
  await settle();
  assert.match(byClass(add.testSlot, "slot-feedback-hint")[0]?.textContent || "", /online and reachable/i);
});

test("Watch Here explains HDR output and preserves the suggested player", () => {
  const { remote } = watchRemote({});
  const handoff = { lane: "handoff", handoff_reason: "hdr_on_sdr" };
  const truth = "This video needs HDR output. Your browser reports an SDR display. Open in Infuse";
  assert.equal(remote.api.handoffHoldText({ ...handoff, truth }), truth);
  assert.equal(remote.api.handoffHoldText(handoff),
    "This video needs HDR output. Your browser reports an SDR display. Open this print below.");
});

const activeRevision = { pin_id: 7, revision: 0 };
const seasonReport = {
  work_id: 51, season: 1, episode: 2, aired: 5, remaining: 4, future: 1, remembered: activeRevision,
  sources: [
    { index: 0, inventory: "inspected", files: 4, run: 1, likely: 1, played: 0, gaps: [3], unknown: [],
      line: "E2 · 4/5 aired files · E3 missing", choice: "private-offer" },
    { index: 1, inventory: "inspected", files: 5, run: 4, likely: 2, played: 1, remembered: true, pick_id: "season:bound",
      line: "Remembered · E2–E5 · 5/5 aired files · Tracks unverified" },
  ],
};

test("a unique phone pick works with both the original TV id and a new TV's exact choice", async () => {
  const { remote, api } = sourcesRemote({
    "GET /api/v1/series/1399?inline_specials=1": () => jsonReply(200, GOT_DETAIL),
    "POST /api/v1/streams/resolve": () => jsonReply(200, {
      candidates: printsCandidates, auto_play: { id: "c2" }, season_plan: seasonReport,
    }),
  });
  await api.connect();
  remote.socket.receive({ type: "device_list", devices: [TV] });
  api.openTitle(api.titleFromItem(GOT));
  await settle();
  remote.elementById("episode-list").children[1].children[1].dispatch("click");
  await settle();
  remote.elementById("print-list").children[0].children[0].dispatch("click");
  remote.elementById("resume-continue").dispatch("click");
  const sent = plays(remote).at(-1);
  assert.equal(printsCandidates.find(c => c.id === sent.stream_id)?.id, "c2");
  assert.equal(sent.season_pick, "season:bound");
  assert.equal(sent.start_secs, 960);
  assert.doesNotMatch(JSON.stringify(sent), /scoped-choice|private-offer/);
});

test("episode Sources keeps evidence on the exact row and forgets only the shown revision", async () => {
  let cleared = false;
  const { remote, api, calls } = sourcesRemote({
    "GET /api/v1/series/1399?inline_specials=1": () => jsonReply(200, GOT_DETAIL),
    "POST /api/v1/streams/resolve": () => jsonReply(200, {
      candidates: printsCandidates, auto_play: { id: "c2" },
      season_plan: cleared ? { ...seasonReport, remembered: null, forgotten: true, sources: [] } : seasonReport,
    }),
    "POST /api/v1/pins/51/clear": () => { cleared = true; return jsonReply(204); },
  });
  await api.connect();
  remote.socket.receive({ type: "device_list", devices: [TV] });
  api.openTitle(api.titleFromItem(GOT));
  await settle();
  remote.elementById("episode-list").children[1].children[1].dispatch("click");
  await settle();
  const sheet = remote.elementById("prints-sheet"), header = remote.elementById("prints-season");
  const list = remote.elementById("print-list");
  assert.match(textOf(header), /5 aired · 4 from here · 1 unaired/);
  assert.match(textOf(list.children[0]), /Remembered · E2–E5/);
  assert.match(textOf(list.children[1]), /E3 missing/);
  assert.doesNotMatch(domStrings(sheet), /private-offer/);
  assert.equal(calls.find(c => c.url.endsWith("/streams/resolve")).headers["X-Velvet-Picker"], "1");
  const button = byClass(header, "text-button")[0];
  button.dispatch("click");
  button.dispatch("click");
  await settle();
  assert.deepEqual(calls.filter(c => c.url.endsWith("/clear")).map(c => c.body), [{ cut: "default", expected: activeRevision }]);
  assert.match(textOf(header), /Automatic pinning off/);
  assert.equal(byClass(list, "print-season").length, 0);
  assert.equal(plays(remote).length, 0);
  list.children[1].children[0].dispatch("click");
  remote.elementById("resume-continue").dispatch("click");
  assert.equal(plays(remote).at(-1).stream_id, "c1");
});

test("season diagnostics are passive, omit private fields and never retry a stale clear", async () => {
  const row = { ...seasonReport.sources[0], line: "private-offer", path: "private-folder",
    missing_tracks: [4], unknown: [5], blocked: [4] };
  const { remote, api, calls } = sourcesRemote({
    "GET /api/v1/diagnostics": () => jsonReply(200, { slots: [], devices: [] }),
    "GET /api/v1/season-plans": () => jsonReply(200, {
      plans: [{ ...seasonReport, sources: [row, seasonReport.sources[1], { index: 2, inventory: "private-folder" }] }],
      remembered: [{ work_id: 51, expected: activeRevision }],
    }),
    "POST /api/v1/pins/51/clear": () => jsonReply(409, {}),
  });
  api.setActiveSetupTab("diagnostics", { load: true });
  await settle();
  const panel = remote.elementById("diag-content");
  const card = byClass(panel, "diag-card").find(c => textOf(c).includes("Season playback"));
  assert.match(textOf(card), /1 in a row.*1 likely to play.*Missing E3.*Unknown E5.*Missing tracks E4.*Inventory unknown/);
  assert.match(textOf(card), /1 reported OK/);
  assert.doesNotMatch(textOf(card), /0 (played|reported OK)/);
  assert.doesNotMatch(domStrings(panel), /private-offer|private-folder/);
  assert.equal(calls.some(c => c.method !== "GET" || c.url.endsWith("/streams/resolve")), false);
  byClass(card, "text-button")[0].dispatch("click");
  await settle();
  assert.deepEqual(calls.filter(c => c.method !== "GET").map(c => c.body), [{ cut: "default", expected: activeRevision }]);
  assert.match(textOf(panel), /Work 51 · Remembered/);
  assert.match(textOf(panel), /This print changed/);
});

test("Watch Here never adopts a TV binding or plays the wrong row for a duplicate supplier ID", async () => {
  const { remote, api, calls } = sourcesRemote({
    "GET /api/v1/series/1399?inline_specials=1": () => jsonReply(200, GOT_DETAIL),
    // A mixed-version server may include its TV-only plan for a browser request.
    "POST /api/v1/streams/resolve": () => jsonReply(200, {
      candidates: printsCandidates.map(c => ({ ...c, id: "duplicate" })),
      auto_play: { id: "duplicate" }, season_plan: seasonReport,
    }),
  });
  await api.connect();
  remote.socket.receive({ type: "device_list", devices: [TV] });
  api.openTitle(api.titleFromItem(GOT));
  await settle();
  remote.elementById("episode-list").children[1].children[1].dispatch("click");
  await settle();
  const list = remote.elementById("print-list");
  const dest = remote.elementById("prints-dest");
  const choose = async mode => {
    dest.dispatch("click", { target: { closest: () => ({ dataset: { dest: mode } }) } });
    await settle();
  };
  assert.equal(list.children[0].children[0].disabled, true);
  assert.match(textOf(list.children[1]), /Remembered/);
  await choose("here");
  assert.equal(remote.elementById("prints-season").hidden, true);
  assert.doesNotMatch(textOf(list), /Remembered|E3 missing|Best match/);
  for (const row of list.children) {
    assert.equal(row.children[0].disabled, true);
    row.children[0].dispatch("click");
  }
  assert.equal(calls.some(c => c.url === "/api/v1/watch"), false);
  assert.equal(plays(remote).length, 0);
  await choose("tv");
  list.children[1].children[0].dispatch("click");
  remote.elementById("resume-continue").dispatch("click");
  assert.equal(plays(remote).at(-1).stream_id, "season:bound");
});

test("Watch Here and Diagnostics distinguish missing FFmpeg from incompatible media", async () => {
  const mkvPlan = {
    plan_id: "plan-ffmpeg",
    expires_at: "2099-01-01T00:00:00Z",
    intent: "catch",
    risk: "medium",
    effects: [],
    preconditions: { room_rev: 1, online: true },
    preview: {
      lane: "handoff",
      handoff_reason: "ffmpeg_missing",
      truth: "Needs FFmpeg on Velvet Brain · Open in VLC",
      start_secs: 60,
    },
  };
  const mkvSession = {
    ...SESSION,
    lane: "handoff",
    handoff_reason: "ffmpeg_missing",
    url: undefined,
    truth: "Needs FFmpeg on Velvet Brain · Open in VLC",
  };
  let diagPayload = {
    version: "0.1.0",
    brain_name: "Brain",
    uptime_secs: 42,
    ranker: "goose-c",
    plugins: [],
    devices: [TV],
  };

  const { remote } = watchRemote(catchRoutes({
    "POST /api/v1/plans": () => [200, mkvPlan],
    "POST /api/v1/plans/plan-ffmpeg/commit": () => [200, {
      plan_id: "plan-ffmpeg",
      command_id: "cmd-1",
      state: "confirmed",
      watch: mkvSession,
    }],
    "GET /api/v1/watch/s1": () => [200, mkvSession],
    "GET /api/v1/diagnostics": () => [200, diagPayload],
  }), { dom: true });
  const { api } = remote;

  // Helper copy distinguishes missing FFmpeg from codec incompatibility and legacy servers.
  assert.match(api.handoffHoldText(mkvSession), /FFmpeg on your Velvet Brain/);
  assert.equal(
    api.handoffHoldText({ lane: "handoff", handoff_reason: "incompatible_media", truth: "This print plays best in VLC" }),
    "This print plays best in VLC",
  );
  assert.equal(api.handoffHoldText({ lane: "handoff" }), "This print plays best in another app");

  await api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();

  // Pre-catch row and Watch Ready confirmation show the actionable FFmpeg truth before opening the player.
  assert.equal(remote.elementById("catch-truth").textContent, "Needs FFmpeg on Velvet Brain · Open in VLC");
  remote.elementById("mode-here").dispatch("click");
  await settle();
  assert.equal(remote.elementById("watch-ready-truth").textContent, "Needs FFmpeg on Velvet Brain · Open in VLC");
  assert.match(remote.elementById("watch-ready-note").textContent, /Install FFmpeg on your Velvet Brain/);

  // Committing enters handoff state with the clear stage message instead of generic VLC-only text.
  remote.elementById("watch-ready-commit").dispatch("click");
  await settle();
  assert.equal(remote.elementById("watch").dataset.state, "handoff");
  assert.equal(remote.elementById("watch-truth").textContent, "Needs FFmpeg on Velvet Brain · Open in VLC");
  assert.match(remote.elementById("watch-hold").textContent, /Browser playback needs FFmpeg on your Velvet Brain/);

  // Diagnostics renders both missing FFmpeg (omitted string field) and present FFmpeg (string version).
  api.openSetupSheet("diagnostics");
  await settle();
  await settle();
  assert.match(textOf(remote.elementById("diag-content")), /FFmpeg.*Not found \(needed for browser playback\)/);

  diagPayload = { ...diagPayload, ffmpeg: "ffmpeg version 5.1.9-0+deb12u1" };
  api.setActiveSetupTab("diagnostics", { load: true });
  await settle();
  await settle();
  assert.match(textOf(remote.elementById("diag-content")), /FFmpeg.*ffmpeg version 5\.1\.9-0\+deb12u1/);
});

test("Browse category switcher: each section is discretely selectable and the measured highlight tracks only that single button", async () => {
  const remote = loadRemoteHelpers({
    fetchImpl: async (url) => {
      const u = new URL(url, "http://127.0.0.1:7420");
      if (u.pathname === "/api/v1/discovery") return jsonReply(200, { categories: [{ id: "movies_trending", label: "Trending", section: "movies", group: "trending" }] });
      if (u.pathname === "/api/v1/anime/discovery") return jsonReply(200, { categories: [{ id: "anime_trending", label: "Trending", section: "anime", group: "trending" }] });
      if (u.pathname === "/api/v1/wrestling/discovery") return jsonReply(200, { categories: [{ id: "wrestling_this_week", label: "This Week", section: "wrestling", group: "trending" }] });
      if (u.pathname === "/api/v1/home") return jsonReply(200, { rails: [] });
      if (u.pathname.startsWith("/api/v1/feed/")) return jsonReply(200, { items: [], has_more: false });
      return jsonReply(404, {});
    },
  });
  const { api } = remote;
  const seg = remote.elementById("browse-sections");
  const makeRadio = (section, id) => {
    const btn = id ? remote.elementById(id) : remote.sandbox.document.createElement("button");
    btn.dataset.section = section;
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", section === "movies" ? "true" : "false");
    btn.tabIndex = section === "movies" ? 0 : -1;
    btn.hidden = section === "wrestling";
    return btn;
  };
  const buttons = [
    makeRadio("movies"),
    makeRadio("tv"),
    makeRadio("anime"),
    makeRadio("wrestling", "browse-section-wrestling"),
    makeRadio("saved"),
  ];
  seg.children = buttons;
  seg.clientLeft = 1;
  seg.clientTop = 1;
  seg.scrollLeft = 0;
  seg.scrollTop = 0;
  const setStyle = new Map();
  seg.style.setProperty = (k, v) => setStyle.set(k, v);

  // Unmeasured layout falls back to direct per-button CSS highlight (hides ::before).
  seg.getBoundingClientRect = () => ({ left: 16, top: 100, width: 358, height: 54 });
  for (const btn of buttons) btn.getBoundingClientRect = () => ({ left: 0, top: 0, width: 0, height: 0 });
  api.syncBrowseSectionThumb();
  assert.equal(seg.dataset.thumbMeasured, "false");

  // Give the 4 visible single-row buttons realistic 390px phone rects.
  const boxes = {
    movies: { left: 21, top: 105, width: 88, height: 44 },
    tv: { left: 113, top: 105, width: 82, height: 44 },
    anime: { left: 199, top: 105, width: 85, height: 44 },
    saved: { left: 288, top: 105, width: 81, height: 44 },
  };
  for (const btn of buttons) {
    btn.getBoundingClientRect = () => (btn.hidden ? { left: 0, top: 0, width: 0, height: 0 } : boxes[btn.dataset.section]);
  }

  for (const section of ["movies", "tv", "anime", "saved"]) {
    api.selectSection(section, { force: true });
    const checked = buttons.filter((b) => b.getAttribute("aria-checked") === "true").map((b) => b.dataset.section);
    const focusable = buttons.filter((b) => b.tabIndex === 0).map((b) => b.dataset.section);
    assert.deepEqual(checked, [section], `only ${section} should be checked`);
    assert.deepEqual(focusable, [section], `only ${section} should be focusable`);
    assert.equal(seg.dataset.thumbMeasured, "true");
    assert.equal(setStyle.get("--thumb-x"), `${(boxes[section].left - 17).toFixed(1)}px`);
    assert.equal(setStyle.get("--thumb-y"), "4.0px");
    assert.equal(setStyle.get("--thumb-w"), `${boxes[section].width.toFixed(1)}px`);
    assert.equal(setStyle.get("--thumb-h"), "44.0px");
    assert.equal(setStyle.get("--thumb-o"), "1");
  }

  // Enabling and then disabling Wrestling while selected cleanly returns exclusive selection to Movies.
  boxes.wrestling = { left: 210, top: 105, width: 77, height: 44 };
  api.applyWrestling({ enabled: true, rev: 1 });
  api.selectSection("wrestling", { force: true });
  assert.deepEqual(buttons.filter((b) => b.getAttribute("aria-checked") === "true").map((b) => b.dataset.section), ["wrestling"]);
  assert.equal(setStyle.get("--thumb-x"), `${(boxes.wrestling.left - 17).toFixed(1)}px`);
  assert.equal(setStyle.get("--thumb-w"), "77.0px");

  api.applyWrestling({ enabled: false, rev: 2 });
  assert.equal(remote.elementById("browse-section-wrestling").hidden, true);
  assert.deepEqual(buttons.filter((b) => b.getAttribute("aria-checked") === "true").map((b) => b.dataset.section), ["movies"]);
  assert.equal(setStyle.get("--thumb-x"), `${(boxes.movies.left - 17).toFixed(1)}px`);
  assert.equal(setStyle.get("--thumb-w"), "88.0px");
});

test("Issue #61: fresh unpaired browser on require_auth=true brain detects pairing via WS close without looping", async () => {
  const sockets = [];
  let pairingProbes = 0;
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/pairing") {
        pairingProbes += 1;
        return jsonReply(200, { brain_name: "Docker Brain", lan_url: "http://192.168.1.50:7420", pair_code: "" });
      }
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 0;
        listeners = new Map();
        constructor(u) { this.url = String(u); sockets.push(this); }
        addEventListener(type, fn) { this.listeners.set(type, fn); }
        close() {}
      },
    },
  });

  await remote.api.connect();
  assert.equal(sockets.length, 1);
  // Simulate HTTP 401 upgrade rejection (browser surfaces only `close`).
  sockets[0].listeners.get("close")?.();
  await settle();

  assert.ok(pairingProbes >= 1, "unpaired WS close must probe /api/v1/pairing");
  assert.equal(remote.api.pairingRequired, true);
  assert.equal(remote.elementById("link-state").dataset.state, "pairing");
  assert.equal(remote.elementById("link-label").textContent, "Pairing needed");
  assert.equal(remote.elementById("pairing-sheet").open, true);
  assert.equal(remote.elementById("pair-manual").open, true);
  assert.equal(remote.elementById("pair-feedback").dataset.state, "", "initial pairing prompt uses neutral tone, not error");
  assert.equal(remote.elementById("pair-feedback").textContent, "This Brain requires pairing.");

  // Subsequent connect() calls must stay stopped instead of looping WebSockets.
  await remote.api.connect();
  assert.equal(sockets.length, 1, "must not open another WebSocket while pairing is required");
});

test("Issue #61: #setup?token= on require_auth=true brain keeps Setup unobstructed, shows pairing notice, and stops WS loop", async () => {
  let wsConstructed = 0;
  let ticketRequests = 0;
  const setupPayload = {
    brain_name: "Unraid Brain",
    lan_url: "http://192.168.1.50:7420",
    needs_setup: true,
    require_auth: true,
    setup_token_required: true,
    setup_unlocked: true,
    slots: [],
  };
  const remote = loadRemoteHelpers({
    dom: true,
    href: "http://192.168.1.50:7420/remote#setup?token=setup-tok-123",
    fetchImpl: async (url, init) => {
      const path = String(url);
      if (path === "/api/v1/setup/status") return jsonReply(200, setupPayload);
      if (path === "/api/v1/pairing") {
        const authed = Boolean(init?.headers?.Authorization);
        return jsonReply(200, {
          brain_name: "Unraid Brain",
          lan_url: "http://192.168.1.50:7420",
          pair_code: authed ? "654321" : "",
        });
      }
      if (path === "/api/v1/pairing/exchange") {
        return jsonReply(200, { token: "fresh-bearer-1", token_type: "Bearer" });
      }
      if (path === "/api/v1/ws/ticket") {
        ticketRequests += 1;
        return jsonReply(200, { ticket: "ws-ticket-1" });
      }
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        listeners = new Map();
        constructor(u) { this.url = String(u); wsConstructed += 1; }
        addEventListener(type, fn) { this.listeners.set(type, fn); }
        close() {}
      },
    },
  });

  await remote.api.applyLocationIntent({ fromHashChange: false });
  await settle();
  await remote.api.connect();
  await settle();

  assert.equal(remote.elementById("setup-sheet").open, true, "Setup sheet stays open");
  assert.equal(remote.elementById("pairing-sheet").open, false, "must not hijack open Setup sheet with Pairing modal");
  assert.equal(remote.elementById("link-state").dataset.state, "pairing");
  assert.equal(remote.elementById("link-label").textContent, "Pairing needed");
  assert.equal(remote.elementById("setup-pairing-notice").hidden, false, "inline pairing notice is shown inside Setup");
  assert.equal(wsConstructed, 0, "connect() skips WS when setup/status already reported require_auth=true");

  // Clicking "Pair this browser" switches cleanly from Setup to Pairing focused on manual code entry.
  remote.elementById("setup-pair-now").dispatch("click");
  await settle();
  assert.equal(remote.elementById("setup-sheet").open, false);
  assert.equal(remote.elementById("pairing-sheet").open, true);
  assert.equal(remote.elementById("pair-manual").open, true);

  // Entering the 6-digit code pairs, clears pairingRequired, hides the notice, and connects via WS ticket.
  remote.elementById("pair-input").value = "482 913";
  remote.elementById("pair-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(remote.api.authToken, "fresh-bearer-1");
  assert.equal(remote.api.pairingRequired, false);
  assert.equal(remote.elementById("setup-pairing-notice").hidden, true);
  assert.equal(ticketRequests, 1);
  assert.equal(wsConstructed, 1);
});

test("Issue #61: closing Setup sheet, failed #pair= link, unpaired HTTP 401, and tapping header pill all guide pairing cleanly", async () => {
  // 1) Closing Setup while unpaired & require_auth=true prompts pairing once; tapping #link-state re-opens it.
  const remote = loadRemoteHelpers({
    dom: true,
    href: "http://192.168.1.50:7420/remote#setup?token=tok",
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, { require_auth: true, setup_token_required: true, setup_unlocked: true, needs_setup: false, slots: [] });
      }
      if (path === "/api/v1/pairing") return jsonReply(200, { brain_name: "Brain", pair_code: "" });
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
  });
  await remote.api.applyLocationIntent({ fromHashChange: false });
  await settle();
  assert.equal(remote.elementById("setup-sheet").open, true);
  assert.equal(remote.elementById("pairing-sheet").open, false);

  remote.elementById("setup-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 10));
  await settle();
  assert.equal(remote.elementById("pairing-sheet").open, true, "closing Setup sheet prompts pairing once");

  remote.elementById("pairing-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 10));
  remote.elementById("link-state").dispatch("click");
  await settle();
  assert.equal(remote.elementById("pairing-sheet").open, true, "tapping Pairing needed pill opens pairing sheet");
  assert.equal(remote.elementById("pair-manual").open, true);

  // 2) Expired/bad #pair= fragment surfaces the exchange error instead of looping silently.
  const badPair = loadRemoteHelpers({
    dom: true,
    href: "http://192.168.1.50:7420/remote#pair=000000",
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/pairing/exchange") return jsonReply(403, { error: "invalid pairing code" });
      if (path === "/api/v1/pairing") return jsonReply(200, { brain_name: "Brain", pair_code: "" });
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
    },
  });
  await badPair.api.applyLocationIntent({ fromHashChange: false });
  await settle();
  assert.equal(badPair.elementById("pairing-sheet").open, true);
  assert.equal(badPair.elementById("pair-feedback").textContent, "That code is invalid or expired.");

  // 3) Unpaired HTTP 401 on a control route (without stored token) also transitions to Pairing needed.
  const http401 = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/home") return jsonReply(401, { code: "UNAUTHORIZED", error: "missing or invalid bearer token" });
      if (path === "/api/v1/pairing") return jsonReply(200, { brain_name: "Brain", pair_code: "" });
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, {});
    },
  });
  await assert.rejects(() => http401.api.getJson("/api/v1/home"));
  await settle();
  assert.equal(http401.api.pairingRequired, true);
  assert.equal(http401.elementById("link-state").dataset.state, "pairing");
  assert.equal(http401.elementById("pairing-sheet").open, true);
});

test("Issue #61 adversarial hardening: single-use 64-hex link, overlapping probes, require_auth disable, Setup deferral, idle card, and #link-state", async () => {
  // 1) 64-hex single-use pairing link token in #pair= exchanges cleanly via { token } and gates reconnectNow() while in flight.
  const linkToken = "a".repeat(64);
  let resolveExchange;
  let exchangeBody = null;
  let earlyWsCount = 0;
  const slowPair = loadRemoteHelpers({
    dom: true,
    href: `http://192.168.1.50:7420/remote#pair=${linkToken}`,
    fetchImpl: (url, init) => {
      const path = String(url);
      if (path === "/api/v1/pairing/exchange") {
        exchangeBody = JSON.parse(init.body);
        return new Promise((resolve) => {
          resolveExchange = () => resolve(jsonReply(200, { token: "tok-from-link", token_type: "Bearer" }));
        });
      }
      if (path === "/api/v1/pairing") return Promise.resolve(jsonReply(200, { brain_name: "Brain", pair_code: "" }));
      return Promise.resolve(jsonReply(200, {}));
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        constructor() { earlyWsCount += 1; }
        addEventListener() {}
        close() {}
      },
    },
  });
  const intentPromise = slowPair.api.applyLocationIntent({ fromHashChange: false });
  // Simulate visibilitychange / online resume arriving mid-exchange.
  slowPair.api.reconnectNow();
  await settle();
  assert.equal(earlyWsCount, 0, "must not open unpaired WebSocket while #pair= exchange is in flight");
  assert.equal(slowPair.elementById("pairing-sheet").open, false, "must not pop erroneous pairing modal during slow valid exchange");
  resolveExchange();
  await intentPromise;
  assert.deepEqual(exchangeBody, { token: linkToken, role: "remote", device_name: "Web Remote" });
  assert.equal(slowPair.api.authToken, "tok-from-link");

  // 2) Astra P1 #1: Overlapping WS-close probe + HTTP 401 probe returning 502 preserves reconnect scheduling.
  let resolveProbe;
  let scheduledDelays = [];
  const sockets = [];
  const overlap = loadRemoteHelpers({
    dom: true,
    fetchImpl: (url) => {
      const path = String(url);
      if (path === "/api/v1/pairing") {
        return new Promise((resolve) => {
          resolveProbe = () => resolve(jsonReply(502, { error: "bad gateway" }));
        });
      }
      if (path === "/api/v1/home") return Promise.resolve(jsonReply(401, { code: "UNAUTHORIZED", error: "auth" }));
      return Promise.resolve(jsonReply(200, {}));
    },
    globals: {
      setTimeout: (fn, ms) => {
        scheduledDelays.push(ms);
        const timer = setTimeout(fn, ms);
        timer.unref?.();
        return timer;
      },
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 0;
        listeners = new Map();
        constructor() { sockets.push(this); }
        addEventListener(t, fn) { this.listeners.set(t, fn); }
        close() {}
      },
    },
  });
  await overlap.api.connect();
  scheduledDelays = [];
  sockets[0].listeners.get("close")?.();
  await assert.rejects(() => overlap.api.getJson("/api/v1/home"));
  resolveProbe();
  await settle();
  assert.equal(overlap.elementById("link-state").dataset.state, "reconnecting");
  assert.ok(scheduledDelays.some((ms) => ms >= 500 && ms < 2000), "must preserve WS reconnect timer after overlapping 502 probe");

  // 3) Astra P1 #2: Disabling require_auth recovers on reconnectNow() AND on loadPairing() returning a live code.
  let openLanNow = false;
  const openSockets = [];
  const recover = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, { require_auth: !openLanNow, setup_token_required: !openLanNow, setup_unlocked: openLanNow, needs_setup: false, slots: [] });
      }
      if (path === "/api/v1/pairing") {
        return jsonReply(200, { brain_name: "Brain", lan_url: "http://192.168.1.50:7420", pair_code: openLanNow ? "654321" : "" });
      }
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, {});
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        listeners = new Map();
        constructor() { openSockets.push(this); }
        addEventListener(t, fn) { this.listeners.set(t, fn); }
        close() {}
      },
    },
  });
  await recover.api.loadSetupStatus({ silent: true });
  await settle();
  assert.equal(recover.api.pairingRequired, true);
  assert.equal(recover.elementById("idle-title").textContent, "Pair this browser");
  assert.equal(recover.elementById("idle-pair").hidden, false);
  assert.equal(recover.elementById("link-state").disabled, false);
  assert.equal(recover.elementById("link-state").getAttribute("aria-label"), "Pairing needed — pair this browser");

  // Brain restarts into open-LAN mode -> resume revalidates and reconnects!
  openLanNow = true;
  recover.api.reconnectNow();
  await settle();
  assert.equal(recover.api.pairingRequired, false, "reconnectNow must clear stale pairingRequired once Brain is open LAN");
  assert.equal(openSockets.length, 1, "must reconnect WebSocket on open LAN");
  openSockets[0].listeners.get("open")?.();
  await settle();
  assert.equal(recover.elementById("link-state").disabled, true, "#link-state must not be interactive while live");
  assert.equal(recover.elementById("idle-pair").hidden, true);

  // 4) Astra P2 #3 & #6 + Opus #12: Stale token + #setup?token= and combined #setup?token=&pair=<bad> do not stack Pairing above Setup and preserve error.
  const combined = loadRemoteHelpers({
    dom: true,
    preset: { "velvet.token": "revoked-tok" },
    href: `http://192.168.1.50:7420/remote#setup?token=setup-tok&pair=${"f".repeat(64)}`,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/pairing/exchange") return jsonReply(403, { error: "invalid or expired" });
      if (path === "/api/v1/ws/ticket") return jsonReply(401, { code: "UNAUTHORIZED", error: "revoked" });
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, { require_auth: true, setup_token_required: true, setup_unlocked: true, needs_setup: false, slots: [] });
      }
      if (path === "/api/v1/pairing") return jsonReply(200, { brain_name: "Brain", pair_code: "" });
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
  });
  await combined.api.applyLocationIntent({ fromHashChange: false });
  await combined.api.connect();
  await settle();
  assert.equal(combined.elementById("setup-sheet").open, true);
  assert.equal(combined.elementById("pairing-sheet").open, false, "revoked token must not stack Pairing above open Setup");
  assert.equal(combined.elementById("setup-pairing-notice").hidden, false);
  assert.equal(combined.elementById("setup-token-gate-foot").hidden, true, "must hide redundant gate footer while pairing notice is shown");

  combined.elementById("setup-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 10));
  await settle();
  assert.equal(combined.elementById("pairing-sheet").open, true, "closing Setup shows deferred pairing prompt");
  assert.equal(combined.elementById("pair-feedback").dataset.state, "error");
  assert.match(combined.elementById("pair-feedback").textContent, /expired|revoked/i);

  // 5) Astra P1 #1 + Opus P1 #1: #pair= hash change returning 409 AUTH_NOT_REQUIRED silently transitions to open LAN and reconnects!
  const openLanSockets = [];
  const openLanTransition = loadRemoteHelpers({
    dom: true,
    href: "http://192.168.1.50:7420/remote#pair=482913",
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/pairing/exchange") return jsonReply(409, { code: "AUTH_NOT_REQUIRED", error: "pairing disabled" });
      if (path === "/api/v1/pairing") return jsonReply(200, { brain_name: "Open Brain", lan_url: "http://192.168.1.50:7420", pair_code: "654321" });
      if (path === "/health") return jsonReply(200, { ok: true });
      return jsonReply(200, {});
    },
    globals: {
      WebSocket: class {
        static OPEN = 1;
        static CONNECTING = 0;
        readyState = 1;
        listeners = new Map();
        constructor() { openLanSockets.push(this); }
        addEventListener(t, fn) { this.listeners.set(t, fn); }
        close() {}
      },
    },
  });
  await openLanTransition.api.applyLocationIntent({ fromHashChange: true });
  await settle();
  assert.equal(openLanTransition.api.pairingRequired, false);
  assert.equal(openLanTransition.elementById("pairing-sheet").open, false, "409 AUTH_NOT_REQUIRED must not pop an error modal");
  assert.equal(openLanSockets.length, 1, "409 AUTH_NOT_REQUIRED must reconnect after clearing pairingExchangeInFlight");
  await openLanTransition.api.loadPairing();
  assert.equal(openLanTransition.elementById("pair-manual").hidden, true, "open-LAN pairing sheet hides dead-end manual entry");

  // 6) Astra P2 #3 + Opus nit: failed #pair= hash change while Setup is ALREADY open does not stack Pairing above Setup,
  // and truncated link tokens get a clear incomplete-link message.
  const hashWhileSetup = loadRemoteHelpers({
    dom: true,
    href: "http://192.168.1.50:7420/remote",
    fetchImpl: async (url) => {
      if (String(url) === "/api/v1/setup/status") {
        return jsonReply(200, { require_auth: true, setup_token_required: true, setup_unlocked: true, needs_setup: false, slots: [] });
      }
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
  });
  hashWhileSetup.api.openSetupSheet("setup");
  await settle();
  hashWhileSetup.sandbox.location.hash = `#pair=${"a".repeat(63)}`;
  await hashWhileSetup.api.applyLocationIntent({ fromHashChange: true });
  await settle();
  assert.equal(hashWhileSetup.elementById("setup-sheet").open, true);
  assert.equal(hashWhileSetup.elementById("pairing-sheet").open, false, "hashchange #pair= failure must not stack above open Setup");
  hashWhileSetup.elementById("setup-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 10));
  await settle();
  assert.equal(hashWhileSetup.elementById("pairing-sheet").open, true);
  assert.match(hashWhileSetup.elementById("pair-feedback").textContent, /incomplete/i);
});

function findTreeNode(root, predicate) {
  if (!root || typeof root !== "object") return null;
  if (predicate(root)) return root;
  for (const child of root.children || []) {
    const match = findTreeNode(child, predicate);
    if (match) return match;
  }
  return null;
}

test("Issue #39: Who's watching renders Kids and lock badges, handles wrong PIN + Retry-After lockout, and unlocks switch", async () => {
  const KIDS = {
    ...EVERYONE,
    id: "profile:kids",
    name: "Kids",
    avatar: "star",
    color: "ochre",
    is_kids: true,
    max_maturity: "pg",
    unrated_policy: "allow_in_allowed_libraries",
    source_policy: { allow_external_sources: false, allow_catalog_search: false, allowed_local_libraries: ["local-kids"], allowed_adapter_libraries: [] },
  };
  const LOCKED_ADULT = { ...ALEX, pin_required: true, pin_length: 4 };
  let selectAttempts = 0;
  const sessionMap = new Map();
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  const { connect, node, roster, sent, storage } = profileFixture({
    "POST /api/v1/profiles/select": (body) => {
      selectAttempts += 1;
      if (body.pin === "0000") return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 2 }];
      if (body.pin === "1111") return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 1 }];
      if (body.pin === "2222") {
        return [429, { code: "PIN_LOCKED", error: "Too many attempts", attempts_left: 0 }, { "Retry-After": "90" }];
      }
      if (body.pin !== "4829") return [403, { code: "PIN_REQUIRED", error: "PIN required", pin_length: 4, pin_target: "household" }];
      roster.active_id = body.profile_id;
      roster.active_restricted = body.profile_id === KIDS.id;
      return [200, structuredClone(roster)];
    },
  }, { globals: { sessionStorage: sessionMock } });

  roster.profiles = [EVERYONE, LOCKED_ADULT, KIDS, GUEST];
  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  roster.active_id = KIDS.id;
  roster.active_restricted = true;
  await connect({ kind: "viewer", name: "Kids", profile_id: KIDS.id });

  node("room-bar").dispatch("click");
  await settle();
  const rows = () => node("audience-list").children;
  // Kids row carries the Kids badge and no lock icon (it is the active row).
  const hasCls = (el, cls) => Boolean(findTreeNode(el, (n) => {
    const raw = `${n.className || ""} ${n.getAttribute?.("class") || ""}`;
    return raw.split(/\s+/).includes(cls);
  }));
  assert.equal(hasCls(rows()[2].children[0], "profile-badge-kids"), true);
  assert.equal(hasCls(rows()[2].children[0], "profile-lock-icon"), false);
  // Everyone and Alex show lock icons while exiting a restricted profile with a Guardian PIN configured.
  assert.equal(hasCls(rows()[0].children[0], "profile-lock-icon"), true);
  assert.equal(hasCls(rows()[1].children[0], "profile-lock-icon"), true);

  // Tapping Everyone proactively opens the Guardian PIN sheet before calling /select.
  rows()[0].children[0].dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter Guardian PIN");
  assert.equal(selectAttempts, 0);

  // Wrong PIN (2 tries left), then wrong PIN (1 try left), then 429 Retry-After lockout.
  node("pin-input").value = "0000";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-input").value, "", "failed PIN must be cleared immediately");
  assert.equal(node("pin-error").textContent, "That PIN didn’t match. 2 tries left.");
  assert.equal(node("pin-error").dataset.tone, "error");

  node("pin-input").value = "1111";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-error").textContent, "That PIN didn’t match. 1 try left.");

  node("pin-input").value = "2222";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-error").dataset.tone, "warn");
  assert.equal(node("pin-error").textContent, "Too many tries. Try again in 1:30");
  assert.equal(node("pin-submit").disabled, true);

  // Closing the sheet clears the lockout timer; reopening and entering the right PIN succeeds.
  node("pin-sheet").close();
  await settle();
  rows()[0].children[0].dispatch("click");
  await settle();
  assert.equal(node("pin-submit").disabled, false);
  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false);
  assert.equal(node("audience-sheet").open, false);
  assert.equal(node("pin-input").value, "");
  assert.equal(sent("/profiles/select").at(-1).body.pin, "4829");
  assert.equal(roster.active_id, "household");
  assert.equal(storage.has("velvet.parental_token"), false, "parental token must never touch localStorage");
});

test("Issue #39: Parental unlock token lives only in sessionStorage, retries blocked profile/setup writes, and locks cleanly", async () => {
  const sessionMap = new Map();
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  let unlockedToken = "ptok_session_secret_1234";
  const reloadHeaders = [];
  const { connect, remote, node, roster, sent, storage } = profileFixture({
    "POST /api/v1/profiles": (body, _calls, init) => {
      if (init.headers["X-Velvet-Parental-Token"] !== unlockedToken) {
        return [403, { code: "PIN_REQUIRED", error: "Guardian PIN required", pin_length: 4, pin_target: "household" }];
      }
      const updated = { ...roster.profiles.find((p) => p.id === body.id), ...body, id: body.id || "profile:new" };
      roster.profiles = [...roster.profiles.filter((p) => p.id !== updated.id), updated];
      return [200, updated];
    },
    "POST /api/v1/profiles/unlock": (body) => {
      if (body.pin !== "4829") return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 3 }];
      return [200, { token: unlockedToken, expires_in_secs: 900, scope_profile_id: "household" }];
    },
    "POST /api/v1/profiles/lock": () => [200, { ok: true }],
    "POST /api/v1/admin/reload": (_body, _calls, init) => {
      reloadHeaders.push(init.headers["X-Velvet-Parental-Token"] || null);
      if (init.headers["X-Velvet-Parental-Token"] !== unlockedToken) {
        return [403, { code: "PIN_REQUIRED", error: "Guardian PIN required", pin_length: 4, pin_target: "household" }];
      }
      return [200, { needs_setup: false, slots: [] }];
    },
  }, { globals: { sessionStorage: sessionMock } });

  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();
  node("room-bar").dispatch("click");
  await settle();
  assert.equal(node("parental-lock-btn").hidden, true);

  // Creating a profile hits 403 PIN_REQUIRED -> prompts Guardian PIN -> unlocks -> retries automatically.
  node("profile-add").dispatch("click");
  node("profile-name").value = "Sam";
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter Guardian PIN");

  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false);
  assert.equal(node("profile-editor").open, false);
  assert.equal(sessionMap.get("velvet.parental_token"), unlockedToken);
  assert.equal(storage.has("velvet.parental_token"), false, "parental token must NEVER be saved in localStorage");
  assert.equal(remote.api.parentalToken, unlockedToken);
  assert.equal(node("parental-lock-btn").hidden, false);
  assert.equal(node("setup-parental-lock").hidden, false);
  const posts = sent("/profiles").filter((c) => c.method === "POST" && c.path === "/api/v1/profiles");
  assert.equal(posts.length, 2);
  assert.equal(posts[1].headers["X-Velvet-Parental-Token"], unlockedToken);

  // Locking revokes on Brain and clears sessionStorage + hides lock buttons.
  node("parental-lock-btn").dispatch("click");
  await settle();
  assert.equal(sent("/profiles/lock").length, 1);
  assert.equal(sessionMap.has("velvet.parental_token"), false);
  assert.equal(remote.api.parentalToken, null);
  assert.equal(node("parental-lock-btn").hidden, true);
  assert.equal(node("setup-parental-lock").hidden, true);

  // Admin mutation while locked hits 403 PIN_REQUIRED -> unlocks -> retries with header.
  node("diag-reload").dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.deepEqual(reloadHeaders, [null, unlockedToken]);
});

test("Issue #39: Profile editor configures kids defaults, maturity/unrated/library allow-lists, and Guardian + adult PINs", async () => {
  const pinCalls = [];
  const { connect, node, roster, sent } = profileFixture({
    "GET /api/v1/profiles/sources": () => [200, {
      local_libraries: [
        { id: "loc-movies", name: "Family Movies", kind: "movies", enabled: true },
        { id: "loc-anime", name: "Anime", kind: "anime", enabled: true },
      ],
      adapters: [
        { id: "jf-1", name: "Jellyfin", kind: "jellyfin", libraries: [{ key: "kids-tv", name: "Kids TV" }, { key: "drama", name: "Drama" }] },
        { id: "wd-1", name: "NAS WebDAV", kind: "webdav", libraries: [] },
      ],
    }],
    "POST /api/v1/profiles/pin": (body) => {
      pinCalls.push(body);
      if (body.profile_id === "household") {
        roster.parental_pin_configured = body.new_pin !== null;
        roster.parental_pin_length = body.new_pin ? body.new_pin.length : null;
      } else {
        const target = roster.profiles.find((p) => p.id === body.profile_id);
        if (target) {
          target.pin_required = body.new_pin !== null;
          target.pin_length = body.new_pin ? body.new_pin.length : null;
        }
      }
      return [200, { ok: true }];
    },
  });

  await connect();
  node("room-bar").dispatch("click");
  await settle();

  // 1) Create a kids profile: toggling is_kids pre-selects PG + allow_in_allowed_libraries.
  node("profile-add").dispatch("click");
  await settle();
  node("profile-name").value = "Maya";
  node("profile-is-kids").checked = true;
  node("profile-is-kids").dispatch("change");
  assert.equal(node("profile-max-maturity").value, "pg");
  assert.equal(node("profile-unrated-policy").value, "allow_in_allowed_libraries");
  assert.equal(node("profile-pin-section").hidden, true, "new/kids profiles do not show adult PIN section");

  // Restrict to selected libraries & turn off external sources.
  node("profile-allow-external").checked = false;
  node("profile-library-scope").value = "selected";
  node("profile-library-scope").dispatch("change");
  assert.equal(node("profile-library-picker").hidden, false);
  const libItems = node("profile-library-list").children;
  assert.equal(libItems.length, 5);
  libItems[0].children[0].checked = true; // loc-movies
  libItems[2].children[0].checked = true; // jf-1/kids-tv
  libItems[4].children[0].checked = true; // wd-1
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();

  const created = sent("/profiles").filter((c) => c.method === "POST" && c.path === "/api/v1/profiles").at(-1).body;
  assert.equal(created.name, "Maya");
  assert.equal(created.is_kids, true);
  assert.equal(created.max_maturity, "pg");
  assert.equal(created.unrated_policy, "allow_in_allowed_libraries");
  assert.deepEqual(created.source_policy, {
    allow_external_sources: false,
    allow_catalog_search: false,
    allowed_local_libraries: ["loc-movies"],
    allowed_adapter_libraries: ["jf-1/kids-tv", "wd-1"],
  });

  // 2) Set & remove Guardian PIN on Everyone (household).
  node("audience-list").children[0].children[1].dispatch("click");
  await settle();
  assert.equal(node("profile-parental-section").hidden, true);
  assert.equal(node("profile-pin-section").hidden, false);
  assert.equal(node("profile-pin-heading").textContent, "Parental PIN (Guardian lock)");
  assert.equal(node("profile-pin-status").textContent, "No PIN set");
  assert.equal(node("profile-pin-remove").hidden, true);

  node("profile-pin-toggle").dispatch("click");
  node("profile-pin-new").value = "4829";
  node("profile-pin-confirm").value = "9999";
  node("profile-pin-save").dispatch("click");
  await settle();
  assert.equal(node("profile-pin-error").textContent, "Those PINs don’t match.");
  assert.equal(pinCalls.length, 0);

  node("profile-pin-confirm").value = "4829";
  node("profile-pin-save").dispatch("click");
  await settle();
  assert.deepEqual(pinCalls.at(-1), { profile_id: "household", new_pin: "4829" });
  assert.equal(node("profile-pin-status").textContent, "4-digit PIN set");
  assert.equal(node("profile-pin-remove").hidden, false);
  assert.equal(node("profile-pin-new").value, "");

  // Remove Guardian PIN (requires current PIN since no parental token is held).
  node("profile-pin-remove").dispatch("click");
  assert.equal(node("profile-pin-current-wrap").hidden, false);
  node("profile-pin-current").value = "4829";
  node("profile-pin-save").dispatch("click");
  await settle();
  assert.deepEqual(pinCalls.at(-1), { profile_id: "household", current_pin: "4829", new_pin: null });
  assert.equal(node("profile-pin-status").textContent, "No PIN set");
  node("profile-editor").close();

  // 3) Set optional adult Profile PIN on Alex.
  node("audience-list").children[1].children[1].dispatch("click");
  await settle();
  assert.equal(node("profile-pin-section").hidden, false);
  assert.equal(node("profile-pin-heading").textContent, "Profile PIN");
  node("profile-pin-toggle").dispatch("click");
  node("profile-pin-new").value = "73915";
  node("profile-pin-confirm").value = "73915";
  node("profile-pin-save").dispatch("click");
  await settle();
  assert.deepEqual(pinCalls.at(-1), { profile_id: ALEX.id, new_pin: "73915" });
  assert.equal(node("profile-pin-status").textContent, "5-digit PIN set");
});

test("Issue #39: CONTENT_BLOCKED (403) renders calm projectionist feedback on Browse, Search, Detail, and Watch Here", async () => {
  const { connect, remote, node } = profileFixture({
    "GET /api/v1/feed/movies_trending": () => [403, { code: "CONTENT_BLOCKED", error: "Not available on this profile." }],
    "GET /api/v1/search": () => [403, { code: "CONTENT_BLOCKED", error: "Catalog search is turned off for this profile." }],
    "GET /api/v1/recall": () => [200, { works: [], entities: [] }],
    "GET /api/v1/series/1399": () => [403, { code: "CONTENT_BLOCKED", error: "This title is outside this profile’s rating." }],
    "POST /api/v1/watch": () => [403, { code: "CONTENT_BLOCKED", error: "Not available on this profile." }],
  });
  await connect();

  // Browse feed blocked
  await remote.api.loadFeed("movies_trending");
  assert.equal(node("browse-status").textContent, "Not available on this profile.");
  assert.equal(node("browse-retry").hidden, true);

  // Search blocked
  node("search-input").value = "Matrix";
  remote.api.runSearch();
  await settle();
  assert.equal(node("search-status").textContent, "Catalog search is turned off for this profile.");
  assert.equal(node("search-retry").hidden, true);

  // Watch Here blocked
  const ok = await remote.api.watchHereTitle({ mediaId: "movie:603", kind: "movie", title: "The Matrix" });
  assert.equal(ok, false);
  assert.equal(node("toast-text").textContent, "Not available on this profile.");
});

test("Issue #197: Watch Here says why no source started, and keeps internal errors private", async () => {
  let reply;
  const { connect, remote, node } = profileFixture({ "POST /api/v1/watch": () => reply });
  await connect();
  const message = async (next) => {
    reply = next;
    assert.equal(await remote.api.watchHereTitle({ mediaId: "movie:603", kind: "movie", title: "The Matrix" }), false);
    return node("toast-text").textContent;
  };

  assert.equal(
    await message([404, {
      code: "NO_SOURCE",
      error: "No source has English subtitles.",
      hint: "Change your subtitle language or open Choose Source to pick a copy manually.",
    }]),
    "No source has English subtitles. Change your subtitle language or open Choose Source to pick a copy manually.",
  );
  assert.equal(
    await message([404, { code: "NO_SOURCE", error: "selected stream has no playable source" }]),
    "Selected stream has no playable source.",
    "no hint, and older wording still reads as a sentence",
  );
  for (const internal of [
    [500, { code: "INTERNAL", error: "sqlite: disk I/O error at /srv/velvet.db", hint: "secret" }],
    [500, { code: "NO_SOURCE", error: "panic in the resolver" }],
    [404, { error: "not found" }],
    [404, { code: "NO_SOURCE" }],
  ]) {
    assert.equal(await message(internal), "Couldn’t start it here", JSON.stringify(internal));
  }
});

test("Issue #39 Review 3 (HIGH #2, LOW #16): whole-adapter expansion drops phantom adapter checkbox, shows Loading libraries…, and tags disabled local libraries", async () => {
  let resolveSources;
  const sourcesPromise = new Promise((resolve) => { resolveSources = resolve; });
  const KIDS = {
    id: "profile:kids",
    name: "Kids",
    avatar: "star",
    color: "ochre",
    is_kids: true,
    max_maturity: "pg",
    unrated_policy: "allow_in_allowed_libraries",
    source_policy: {
      allow_external_sources: false,
      allow_catalog_search: false,
      allowed_local_libraries: [],
      allowed_adapter_libraries: ["home-jf"],
    },
  };
  const { connect, node, roster, sent } = profileFixture({
    "GET /api/v1/profiles/sources": () => sourcesPromise,
  });
  roster.profiles = [EVERYONE, ALEX, KIDS, GUEST];
  await connect();

  node("room-bar").dispatch("click");
  await settle();

  // While /api/v1/profiles/sources is still in flight, new profile picker shows "Loading libraries…" instead of "Library list unavailable.".
  node("profile-add").dispatch("click");
  node("profile-library-scope").value = "selected";
  node("profile-library-scope").dispatch("change");
  assert.equal(node("profile-library-empty").hidden, false);
  assert.equal(node("profile-library-empty").textContent, "Loading libraries…");
  node("profile-editor").close();

  // Edit Kids whose allow-list currently holds whole-adapter "home-jf", then resolve sources with sub-libraries + a disabled local library.
  node("audience-list").children[2].children[1].dispatch("click");
  resolveSources([200, {
    local_libraries: [
      { id: "loc-archive", name: "Archive", kind: "movies", enabled: false },
    ],
    adapters: [
      {
        id: "home-jf",
        name: "Home Jellyfin",
        kind: "jellyfin",
        libraries: [
          { key: "kids", name: "Kids" },
          { key: "movies", name: "Movies" },
        ],
      },
    ],
  }]);
  await settle();

  const rows = node("profile-library-list").children;
  // Exactly 3 items: loc-archive (disabled), home-jf/kids, home-jf/movies — NO phantom "home-jf" checkbox.
  assert.equal(rows.length, 3);
  assert.ok(rows[0].className.split(/\s+/).includes("is-disabled"), "disabled local library must be visually tagged");
  assert.match(rows[0].children[2].textContent, /disabled/);
  assert.equal(rows[1].children[0].value, "home-jf/kids");
  assert.equal(rows[1].children[0].checked, true);
  assert.equal(rows[2].children[0].value, "home-jf/movies");
  assert.equal(rows[2].children[0].checked, true);
  assert.equal(rows.some((r) => r.children[0].value === "home-jf"), false, "whole-adapter id must not remain as a phantom checkbox");

  // Uncheck "movies" and save -> must submit ONLY ["home-jf/kids"], NEVER "home-jf".
  rows[2].children[0].checked = false;
  node("profile-form").dispatch("submit", { preventDefault() {} });
  await settle();

  const saved = sent("/profiles").filter((c) => c.method === "POST" && c.path === "/api/v1/profiles").at(-1).body;
  assert.deepEqual(saved.source_policy.allowed_adapter_libraries, ["home-jf/kids"]);
});

test("Issue #39 Review 3 (HIGH #3): device profile POST and offline TV DELETE send X-Velvet-Parental-Token and retry after Guardian PIN unlock", async () => {
  const sessionMap = new Map();
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  const unlockedToken = "ptok_device_mgmt_1234";
  const profileHeaders = [];
  const deleteHeaders = [];
  const offlineTv = {
    device_id: "tv-old",
    name: "Bedroom TV",
    online: false,
    profile: { audio_output: "stereo_pcm" },
  };
  const { connect, remote, node, roster } = profileFixture({
    "GET /api/v1/setup/status": () => [200, { needs_setup: false, slots: [], setup_token_required: false, setup_unlocked: true }],
    "GET /api/v1/diagnostics": () => [200, {
      brain_name: "Living Room Brain",
      needs_setup: false,
      slots: [],
      devices: [
        { device_id: TV.device_id, name: TV.name, online: true, profile: { audio_output: "stereo_pcm" } },
        offlineTv,
      ],
    }],
    "POST /api/v1/profiles/unlock": (body) => {
      if (body.pin !== "4829") return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 2 }];
      return [200, { token: unlockedToken, expires_in_secs: 900, scope_profile_id: "household" }];
    },
    "POST /api/v1/profiles/lock": () => [200, { ok: true }],
    "POST /api/v1/devices/tv-1/profile": (_body, _calls, init) => {
      profileHeaders.push(init.headers["X-Velvet-Parental-Token"] || null);
      if (init.headers["X-Velvet-Parental-Token"] !== unlockedToken) {
        return [403, { code: "PIN_REQUIRED", error: "Guardian PIN required", pin_length: 4, pin_target: "household" }];
      }
      return [200, { audio_output: "hdmi_earc" }];
    },
    "DELETE /api/v1/devices/tv-old": (_body, _calls, init) => {
      deleteHeaders.push(init.headers["X-Velvet-Parental-Token"] || null);
      if (init.headers["X-Velvet-Parental-Token"] !== unlockedToken) {
        return [403, { code: "PIN_REQUIRED", error: "Guardian PIN required", pin_length: 4, pin_target: "household" }];
      }
      return [204, null];
    },
  }, { globals: { sessionStorage: sessionMock } });

  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();

  remote.api.openSetupSheet("diagnostics");
  await settle();

  // 1) POST /api/v1/devices/{id}/profile hits 403 PIN_REQUIRED -> prompts Guardian PIN -> retries with token.
  const earcBtn = findAll(node("diag-content"), (el) => el.textContent === "HDMI eARC")[0];
  assert.ok(earcBtn, "Diagnostics must render TV audio profile buttons");
  earcBtn.dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter Guardian PIN");
  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false);
  assert.deepEqual(profileHeaders, [null, unlockedToken]);

  // Lock parental controls again, then test DELETE /api/v1/devices/{id} hitting 403 PIN_REQUIRED -> prompts -> retries.
  remote.api.setParentalToken(null);
  const removeBtn = findAll(node("diag-content"), (el) => el.textContent === "Remove offline TV")[0];
  assert.ok(removeBtn, "Diagnostics must render Remove offline TV button");
  removeBtn.dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false);
  assert.deepEqual(deleteHeaders, [null, unlockedToken]);
});

test("Issue #39 Review 3 (HIGH #4, MEDIUM #12): Setup sheet unlocks via Guardian PIN gate and re-locks immediately via #setup-parental-lock", async () => {
  const sessionMap = new Map();
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  const unlockedToken = "ptok_setup_gate_5678";
  let statusCalls = 0;
  const requirePin = (_body, _calls, init) => {
    if (init.headers["X-Velvet-Parental-Token"] !== unlockedToken) {
      return [403, { code: "PIN_REQUIRED", error: "Guardian PIN required", pin_length: 4, pin_target: "household" }];
    }
    return null;
  };
  const { connect, remote, node, roster } = profileFixture({
    "GET /api/v1/setup/status": (body, calls, init) => {
      statusCalls += 1;
      return requirePin(body, calls, init) || [200, {
        brain_name: "Home Brain",
        needs_setup: false,
        setup_token_required: false,
        setup_unlocked: true,
        slots: [{ slot: "tmdb", role: "catalog", label: "TMDb", configured: true, status: "ok" }],
      }];
    },
    "GET /api/v1/setup/addons": (body, calls, init) => requirePin(body, calls, init) || [200, { addons: [], builtin_scrapers: true }],
    "GET /api/v1/libraries": (body, calls, init) => requirePin(body, calls, init) || [200, { libraries: [] }],
    "GET /api/v1/adapters": (body, calls, init) => requirePin(body, calls, init) || [200, { adapters: [] }],
    "GET /api/v1/plugins": (body, calls, init) => requirePin(body, calls, init) || [200, { plugins: [] }],
    "POST /api/v1/profiles/unlock": (body) => {
      if (body.pin !== "4829") return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 3 }];
      return [200, { token: unlockedToken, expires_in_secs: 900, scope_profile_id: "household" }];
    },
    "POST /api/v1/profiles/lock": () => [200, { ok: true }],
  }, { globals: { sessionStorage: sessionMock } });

  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();

  // Open Setup while locked: shows Guardian PIN unlock button in #setup-token-gate, NO raw error banner, NO protected groups.
  remote.api.openSetupSheet("setup");
  await settle();
  assert.equal(node("setup-token-gate").hidden, false);
  assert.equal(node("setup-parental-gate").hidden, false);
  assert.equal(node("setup-token-section").hidden, true);
  assert.equal(node("setup-error").hidden, true, "403 PIN_REQUIRED must not render a raw #setup-error banner");
  assert.equal(node("setup-groups").children.length, 0);

  // Unlock via Guardian PIN button inside #setup-token-gate.
  node("setup-parental-unlock").dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter Guardian PIN");
  node("pin-input").value = "4829";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();

  assert.equal(node("pin-sheet").open, false);
  assert.equal(node("setup-token-gate").hidden, true);
  assert.equal(node("setup-parental-lock").hidden, false);
  assert.ok(node("setup-groups").children.length > 0, "Setup sections must populate after Guardian PIN unlock");

  // Re-lock via #setup-parental-lock while #setup-sheet is open -> immediately clears sections, refreshes setup status, and re-shows gate.
  const callsBeforeLock = statusCalls;
  node("setup-parental-lock").dispatch("click");
  await settle();
  assert.equal(remote.api.parentalToken, null);
  assert.equal(node("setup-parental-lock").hidden, true);
  assert.equal(node("setup-groups").children.length, 0, "Protected setup sections must clear immediately on lock");
  assert.equal(node("setup-progress").hidden, true);
  assert.equal(node("setup-token-gate").hidden, false);
  assert.equal(node("setup-parental-gate").hidden, false);
  assert.equal(node("setup-error").hidden, true);
  assert.ok(statusCalls > callsBeforeLock, "lockParentalControls must refresh loadSetupStatus()");

  // MEDIUM #12: #setup-parental-lock meets 44px touch target floor.
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /#setup-parental-lock\s*\{[^}]*min-height:\s*44px/);
});

test("Issue #39 Review 3 (HIGH #5, LOW #15): selectProfile early-returns, epoch races, and 409 playback_active settle PIN modal cleanly and preserve entered PIN", async () => {
  const LOCKED_ADULT = { ...ALEX, pin_required: true, pin_length: 4 };
  let resolveSelect = null;
  let mode = "playback_active";
  const selectBodies = [];
  const { connect, remote, node, roster } = profileFixture({
    "POST /api/v1/profiles/select": (body) => {
      selectBodies.push(body);
      if (mode === "playback_active" && !body.stop_playback) {
        return [409, { error: "playback_active" }];
      }
      if (mode === "hang") {
        return new Promise((resolve) => { resolveSelect = resolve; });
      }
      roster.active_id = body.profile_id;
      return [200, structuredClone(roster)];
    },
  });
  roster.profiles = [EVERYONE, LOCKED_ADULT, GUEST];
  await connect();

  // 1) 409 playback_active -> closes PIN sheet, opens confirm, and "Stop and switch" reuses the entered PIN without re-prompting.
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  node("pin-input").value = "7391";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false, "PIN sheet must close cleanly on 409 playback_active");
  assert.equal(node("pin-submit").disabled, false);
  assert.equal(node("profile-confirm").open, true);

  node("profile-proceed").dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, false, "Stop and switch must NOT prompt for the PIN a second time");
  assert.equal(selectBodies.length, 2);
  assert.equal(selectBodies[1].stop_playback, true);
  assert.equal(selectBodies[1].pin, "7391");
  assert.equal(roster.active_id, LOCKED_ADULT.id);

  // Switch back to Everyone, then test TV going offline while PIN sheet is open -> Promise settles, #pin-submit re-enables.
  mode = "normal";
  roster.active_id = "household";
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, audience: { kind: "household" }, now_playing: null }] });
  await settle();
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);

  remote.socket.receive({ type: "device_list", devices: [{ ...TV, online: false, audience: { kind: "household" }, now_playing: null }] });
  node("pin-input").value = "7391";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-submit").disabled, false, "early-return offline TV must settle Promise and re-enable #pin-submit");
  assert.match(node("pin-error").textContent, /asleep/);
  node("pin-sheet").close();

  // 3) Mid-flight profiles.epoch change settles PIN modal Promise cleanly instead of hanging #pin-submit.
  mode = "hang";
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, online: true, audience: { kind: "household" }, now_playing: null }] });
  await settle();
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  await settle();
  node("pin-input").value = "7391";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-submit").disabled, true);

  // Room switches to another TV mid-flight (advancing profiles.epoch), then old /select finishes.
  remote.socket.receive({
    type: "device_list",
    devices: [
      { id: "tv-2", name: "Den", online: true, audience: { kind: "household" }, now_playing: null },
    ],
  });
  resolveSelect([200, structuredClone(roster)]);
  await settle();
  assert.equal(node("pin-sheet").open, false, "mid-flight epoch change must still settle and close PIN sheet");
  assert.equal(node("pin-submit").disabled, false);
});

test("Issue #39 Review 3 (HIGH #6, MEDIUM #7, MEDIUM #8, LOW #13, LOW #14): PIN token scoping, setupToken PIN reset, lockout submit guard, sr-only label, and pinTarget preference", async () => {
  const sessionMap = new Map();
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  const householdToken = "ptok_household_valid";
  const alexOneShotToken = "ptok_alex_oneshot";
  const pinRequestHeaders = [];
  const unlockBodies = [];
  const adminRetryHeaders = [];
  const LOCKED_ADULT = { ...ALEX, pin_required: true, pin_length: 4 };
  let selectCalls = 0;

  sessionMap.set("velvet.setup_token", "a".repeat(64));
  sessionMap.set("velvet.parental_token", householdToken);

  const { connect, remote, node, roster } = profileFixture({
    "POST /api/v1/profiles/pin": (body, _calls, init) => {
      pinRequestHeaders.push({
        body,
        setup: init.headers["X-Velvet-Setup-Token"] || null,
        parental: init.headers["X-Velvet-Parental-Token"] || null,
      });
      if (body.profile_id === "household") {
        roster.parental_pin_configured = body.new_pin !== null;
        roster.parental_pin_length = body.new_pin ? body.new_pin.length : null;
      }
      return [200, { ok: true }];
    },
    "POST /api/v1/profiles/unlock": (body) => {
      unlockBodies.push(body);
      if (body.profile_id === ALEX.id && body.pin === "7391") {
        return [200, { token: alexOneShotToken, expires_in_secs: 300, scope_profile_id: ALEX.id }];
      }
      return [403, { code: "PIN_INVALID", error: "Incorrect PIN", attempts_left: 2 }];
    },
    "POST /api/v1/admin/reload": (_body, _calls, init) => {
      adminRetryHeaders.push(init.headers["X-Velvet-Parental-Token"] || null);
      if (init.headers["X-Velvet-Parental-Token"] !== alexOneShotToken) {
        return [403, { code: "PIN_REQUIRED", error: "Profile PIN required", pin_length: 4, pin_target: ALEX.id }];
      }
      return [200, { needs_setup: false, slots: [] }];
    },
    "POST /api/v1/profiles/select": (body) => {
      selectCalls += 1;
      if (body.pin === "9999") {
        return [429, { code: "PIN_LOCKED", error: "Locked", attempts_left: 0 }, { "Retry-After": "45" }];
      }
      if (!body.pin) {
        return [403, { code: "PIN_REQUIRED", error: "PIN required", pin_length: 4, pin_target: "household" }];
      }
      roster.active_id = body.profile_id;
      return [200, structuredClone(roster)];
    },
  }, { globals: { sessionStorage: sessionMock } });

  roster.profiles = [EVERYONE, LOCKED_ADULT, GUEST];
  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();

  // LOW #13: locked profile button includes <span class="sr-only">, PIN required</span>.
  node("room-bar").dispatch("click");
  await settle();
  const alexBtn = node("audience-list").children[1].children[0];
  const srLock = findTreeNode(alexBtn, (n) => n.className === "sr-only" && n.textContent === ", PIN required");
  assert.ok(srLock, "locked profile button must expose screen-reader ', PIN required' text");

  // HIGH #6 + MEDIUM #7: 403 PIN_REQUIRED with pin_target=profile:alex must NOT wipe household parentalToken,
  // must label prompt "Enter PIN for Alex", and must NOT overwrite global parentalToken with alexOneShotToken.
  node("diag-reload").dispatch("click");
  await settle();
  assert.equal(remote.api.parentalToken, householdToken, "non-household PIN_REQUIRED must not wipe household parentalToken");
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter PIN for Alex");
  node("pin-input").value = "7391";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-sheet").open, false);
  assert.equal(remote.api.parentalToken, householdToken, "profile-scoped unlock token must not overwrite global parentalToken");
  assert.equal(sessionMap.get("velvet.parental_token"), householdToken);
  assert.deepEqual(unlockBodies.at(-1), { pin: "7391", profile_id: ALEX.id });
  assert.deepEqual(adminRetryHeaders, [householdToken, alexOneShotToken]);

  // HIGH #6: Changing (not just removing) the Guardian PIN clears parentalToken AND passes X-Velvet-Setup-Token when setupToken is held.
  node("audience-list").children[0].children[1].dispatch("click");
  await settle();
  node("profile-pin-toggle").dispatch("click");
  assert.equal(node("profile-pin-current-wrap").hidden, true);
  node("profile-pin-new").value = "5511";
  node("profile-pin-confirm").value = "5511";
  node("profile-pin-save").dispatch("click");
  await settle();
  assert.equal(pinRequestHeaders.at(-1).setup, "a".repeat(64), "/api/v1/profiles/pin must send X-Velvet-Setup-Token when setupToken is held");
  assert.equal(remote.api.parentalToken, null, "changing Guardian PIN must immediately clear parentalToken");
  assert.equal(sessionMap.has("velvet.parental_token"), false);
  node("profile-editor").close();

  // LOW #14 + MEDIUM #8: promptSwitchPin prefers err.pinTarget === "household", and lockout timer ignores Enter/keypad submits.
  // Clear local pin_required so click reaches POST /select and receives server pin_target: "household".
  LOCKED_ADULT.pin_required = false;
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[1].children[0].dispatch("click");
  await settle();
  assert.equal(node("pin-sheet").open, true);
  assert.equal(node("pin-heading").textContent, "Enter Guardian PIN", "promptSwitchPin must prefer server err.pinTarget === 'household'");

  node("pin-input").value = "9999";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(node("pin-submit").disabled, true);
  assert.equal(node("pin-error").textContent, "Too many tries. Try again in 0:45");
  const callsAtLockout = selectCalls;

  // Enter submit and keypad clicks during active lockout timer must be ignored completely.
  node("pin-input").value = "5511";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  const key1 = findAll(node("pin-keypad"), (el) => el.dataset?.pinDigit === "1")[0];
  key1?.dispatch("click");
  await settle();
  assert.equal(selectCalls, callsAtLockout, "submit during lockout must be ignored");
  assert.equal(node("pin-error").textContent, "Too many tries. Try again in 0:45");
  node("pin-sheet").close();
});

test("GHSA-c28x: the first Guardian PIN asks for a setup token, and the PIN alone never claims to unlock Setup", async () => {
  const setupToken = "b".repeat(64);
  const unlockToken = "ptok_not_a_credential";
  const pinHeaders = [];
  const { connect, remote, node, roster } = profileFixture({
    // An open Brain after setup: only a setup token unlocks settings.
    "GET /api/v1/setup/status": (_body, _calls, init) => [200, {
      needs_setup: false,
      require_auth: false,
      setup_token_required: true,
      setup_unlocked: init.headers["X-Velvet-Setup-Token"] === setupToken,
      slots: [],
    }],
    "POST /api/v1/profiles/pin": (body, _calls, init) => {
      pinHeaders.push(init.headers["X-Velvet-Setup-Token"] || null);
      if (init.headers["X-Velvet-Setup-Token"] !== setupToken) {
        return [401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" }];
      }
      roster.parental_pin_configured = true;
      roster.parental_pin_length = body.new_pin.length;
      return [200, { ok: true }];
    },
    "POST /api/v1/profiles/unlock": () => [200, { token: unlockToken, expires_in_secs: 900, scope_profile_id: "household" }],
  });
  await connect();

  const savePin = async () => {
    node("profile-pin-toggle").dispatch("click");
    node("profile-pin-new").value = "5511";
    node("profile-pin-confirm").value = "5511";
    node("profile-pin-save").dispatch("click");
    await settle();
  };
  const submitToken = async () => {
    node("setup-token-input").value = setupToken;
    node("setup-token-form").dispatch("submit", { preventDefault() {} });
    await settle();
  };
  node("room-bar").dispatch("click");
  await settle();
  node("audience-list").children[0].children[1].dispatch("click");
  await settle();

  await savePin();
  assert.deepEqual(pinHeaders, [null]);
  assert.match(node("profile-pin-error").textContent, /needs a setup token/);
  assert.equal(node("pin-sheet").open, false, "there is no Guardian PIN to ask for yet");

  // Unlocking Setup with a token lets the same save through.
  remote.api.openSetupSheet("setup");
  await settle();
  assert.equal(node("setup-token-section").hidden, false);
  await submitToken();
  assert.equal(node("setup-token-gate").hidden, true);
  await savePin();
  assert.deepEqual(pinHeaders, [null, setupToken]);
  assert.equal(node("profile-pin-error").hidden, true);

  // The accepted setup token also opens the Guardian lock it just created.
  remote.api.setActiveSetupTab("setup", { load: true });
  await settle();
  assert.equal(node("setup-token-gate").hidden, true);

  // Without it, the PIN opens only its own gate and the token is still required.
  node("setup-token-clear").dispatch("click");
  await settle();
  assert.equal(node("setup-parental-gate").hidden, false);
  assert.equal(node("setup-token-section").hidden, false);
  node("setup-parental-unlock").dispatch("click");
  await settle();
  node("pin-input").value = "5511";
  node("pin-form").dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(remote.api.parentalToken, unlockToken);
  assert.equal(node("setup-parental-gate").hidden, true);
  assert.equal(node("setup-token-section").hidden, false);
  assert.match(node("toast-text").textContent, /still need a setup token/);
});

const lockFixtureText = (root) => [root?.textContent || "", ...(root?.children || []).map(lockFixtureText)].join(" ");

test("GHSA-c28x review: an accepted setup token closes the Guardian gate, and late replies from before it change nothing", async () => {
  const setupToken = "c".repeat(64);
  const locked = [403, { code: "PIN_REQUIRED", error: "Enter PIN to continue.", pin_target: "household", pin_length: 4 }];
  const noToken = [401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" }];
  const late = {};
  let hold = false;
  const answer = (name, body) => (_body, _calls, init) => {
    if (init.headers["X-Velvet-Setup-Token"] === setupToken) return [200, body];
    if (hold) return new Promise((resolve) => { late[name] = resolve; });
    return locked;
  };
  const { connect, remote, node, roster } = profileFixture({
    "GET /api/v1/setup/status": (_body, _calls, init) => {
      const unlocked = init.headers["X-Velvet-Setup-Token"] === setupToken;
      const reply = [200, { needs_setup: false, setup_token_required: true, setup_unlocked: unlocked, slots: [] }];
      if (unlocked && hold) return new Promise((resolve) => { late.verify = () => resolve(reply); });
      return reply;
    },
    "GET /api/v1/setup/addons": answer("addons", { addons: [], builtin_scrapers: true }),
    "GET /api/v1/setup/local-libraries": answer("libraries", { libraries: [] }),
  });
  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();
  const submitToken = () => {
    node("setup-token-input").value = setupToken;
    node("setup-token-form").dispatch("submit", { preventDefault() {} });
  };

  // An earlier 403 PIN_REQUIRED must not keep the gate up beside "unlocked".
  remote.api.openSetupSheet("setup");
  await settle();
  assert.equal(node("setup-parental-gate").hidden, false);
  submitToken();
  await settle();
  assert.equal(node("toast-text").textContent, "Brain settings unlocked");
  assert.equal(node("setup-parental-gate").hidden, true);
  assert.equal(node("setup-token-gate").hidden, true);

  // Replies to requests sent before the token arrive while it is checked, and after.
  node("setup-token-clear").dispatch("click");
  await settle();
  hold = true;
  remote.api.setActiveSetupTab("setup", { load: true });
  await settle();
  assert.ok(late.addons && late.libraries, "protected requests are in flight");
  submitToken();
  await settle();
  late.libraries(noToken);
  await settle();
  hold = false;
  late.verify();
  await settle();
  late.addons(locked);
  await settle();
  assert.equal(remote.api.setupView.unlocked, true, "a late 401 must not discard the new token");
  assert.equal(node("setup-parental-gate").hidden, true);
  assert.equal(node("setup-token-gate").hidden, true);
});

test("GHSA-c28x review: locking Setup removes the Trakt account at once, and no late reply brings it back", async () => {
  const setupToken = "d".repeat(64);
  const account = { username: "privateuser", name: "Private User" };
  const statusTokens = [];
  const late = {};
  let hold = false;
  let expired = false;
  const held = (name, reply) => (hold ? new Promise((resolve) => { late[name] = () => resolve(reply); }) : reply);
  const { connect, remote, node } = profileFixture({
    "GET /api/v1/setup/status": (_body, _calls, init) => {
      const token = init.headers["X-Velvet-Setup-Token"] || null;
      statusTokens.push(token);
      const unlocked = token === setupToken;
      const reply = [200, {
        needs_setup: false,
        setup_token_required: true,
        setup_unlocked: unlocked,
        slots: [{
          slot: "trakt", label: "Trakt", role: "catalog", auth_mode: "oauth_device",
          configured: true, signed_in: true, account: unlocked ? account : null,
        }],
      }];
      return unlocked ? held("status", reply) : reply;
    },
    "POST /api/v1/setup/validate": () => (expired
      ? [401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" }]
      : held("validate", [200, { valid: true, account }])),
  });
  await connect();
  remote.api.openSetupSheet("setup");
  await settle();
  const unlock = async () => {
    node("setup-token-input").value = setupToken;
    node("setup-token-form").dispatch("submit", { preventDefault() {} });
    await settle();
  };
  const shown = () => lockFixtureText(node("setup-groups")) + lockFixtureText(node("toast-text"));
  const testTrakt = async () => {
    findAll(node("setup-groups"), (n) => n.textContent === "Test")[0].dispatch("click");
    await settle();
  };
  await unlock();
  await testTrakt();
  assert.match(shown(), /Connected to Trakt as @privateuser/);

  // Lock while a status load and a Trakt test are both in flight.
  hold = true;
  remote.api.setActiveSetupTab("setup", { load: true });
  await testTrakt();
  assert.ok(late.status && late.validate);
  hold = false;
  node("setup-token-clear").dispatch("click");
  assert.doesNotMatch(shown(), /privateuser|Private User/i, "the account goes before any reply arrives");
  assert.equal(node("setup-token-gate").hidden, false);
  await settle();
  assert.equal(statusTokens.at(-1), null, "the redacted status is loaded without the token");
  late.status();
  late.validate();
  await settle();
  assert.doesNotMatch(shown(), /privateuser|Private User/i);
  assert.equal(remote.api.setupView.unlocked, false);

  // An expired token locks the page too.
  await unlock();
  assert.match(shown(), /privateuser/);
  expired = true;
  await testTrakt();
  assert.doesNotMatch(shown(), /privateuser|Private User/i);
  assert.equal(node("setup-token-section").hidden, false);
});

/** An open Brain after setup, with one of everything Setup protects. `state` steers its replies. */
function protectedSetupFixture(setupToken, state) {
  const account = { username: "privateuser", name: "Private User" };
  const noToken = [401, { code: "SETUP_TOKEN_REQUIRED", error: "an admin, setup, or bearer token is required" }];
  const late = {};
  const guard = (name, body) => (_body, _calls, init) => {
    const ok = init.headers["X-Velvet-Setup-Token"] === setupToken && !state.expired;
    const reply = ok ? [200, body] : noToken;
    return state.hold?.includes(name) ? new Promise((resolve) => { late[name] = () => resolve(reply); }) : reply;
  };
  const fixture = profileFixture({
    "GET /api/v1/setup/status": (_body, _calls, init) => {
      const unlocked = init.headers["X-Velvet-Setup-Token"] === setupToken && !state.expired;
      const reply = [200, {
        needs_setup: false,
        setup_token_required: true,
        setup_unlocked: unlocked,
        slots: [
          { slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: false },
          {
            slot: "trakt", label: "Trakt", role: "catalog", auth_mode: "oauth_device",
            configured: true, signed_in: true, account: unlocked ? account : null,
          },
        ],
      }];
      return state.hold?.includes("status") ? new Promise((resolve) => { late.status = () => resolve(reply); }) : reply;
    },
    "GET /api/v1/setup/addons": guard("addons", {
      addons: [{ id: "a1", name: "Secret Addon", origin: "https://addon.example.com", enabled: true }],
      builtin_scrapers: true,
    }),
    "GET /api/v1/setup/local-libraries": guard("libraries", {
      libraries: [{ id: "l1", name: "Secret Library", path: "/media/secret", kind: "movies", enabled: true }],
    }),
    "GET /api/v1/setup/adapters": guard("servers", { adapters: [] }),
    "GET /api/v1/setup/plugins": guard("plugins", { plugins: [] }),
    "GET /api/v1/diagnostics": guard("diagnostics", { version: "0.8.0", brain_name: "Secret Brain", slots: [], devices: [], plugins: [], addons: [], adapters: [], recent_resolves: [] }),
    "GET /api/v1/streams/lan/telemetry": guard("telemetry", {}),
    "POST /api/v1/setup/addons/validate": guard("verify", { valid: true, status: "ok" }),
    "POST /api/v1/setup/validate": guard("validate", { valid: true, account }),
    "POST /api/v1/setup/secrets": guard("secrets", { slot: "tmdb", configured: true, validated: true }),
  });
  const { remote, node } = fixture;
  const button = (text) => findAll(node("setup-groups"), (n) => n.textContent === text)[0];
  return {
    ...fixture,
    late,
    button,
    shown: () => ["setup-groups", "diag-content", "toast-text"].map((id) => lockFixtureText(node(id))).join(" "),
    unlock: async () => {
      node("setup-token-input").value = setupToken;
      node("setup-token-form").dispatch("submit", { preventDefault() {} });
      await settle();
    },
    openTab: async (tab) => {
      remote.api.setActiveSetupTab(tab, { load: true });
      await settle();
    },
  };
}

test("GHSA-c28x review: an expired setup token clears everything Setup loaded, and late replies stay out", async () => {
  const SECRETS = /privateuser|Private User|Secret (?:Addon|Library|Brain)/i;
  const state = { expired: false, hold: null };
  const fx = protectedSetupFixture("e".repeat(64), state);
  const { connect, remote, node, late, button, shown, unlock, openTab } = fx;
  await connect();
  remote.api.openSetupSheet("setup");
  await settle();

  const loadEverything = async () => {
    state.expired = false;
    await unlock();
    await openTab("diagnostics");
    await openTab("setup");
    for (const secret of [/privateuser/, /Secret Addon/, /Secret Library/, /Secret Brain/]) assert.match(shown(), secret);
    assert.equal(node("diag-copy").disabled, false);
  };
  const assertCleared = (when) => {
    assert.doesNotMatch(shown(), SECRETS, when);
    assert.equal(node("diag-copy").disabled, true, when);
    assert.equal(remote.api.setupView.unlocked, false, when);
    assert.equal(node("setup-token-section").hidden, false, when);
  };

  // A 401 on one action ends the session while older, authorized replies are still on their way.
  await loadEverything();
  state.hold = ["status", "addons", "libraries"];
  await openTab("setup");
  state.hold = ["validate", "verify"];
  button("Test").dispatch("click");
  findAll(node("setup-groups"), (n) => n.type === "button" && lockFixtureText(n).trim() === "Verify")[0].dispatch("click");
  await settle();
  state.hold = null;
  state.expired = true;
  // The key being typed survives the 401 so it can be sent again after unlocking.
  const keyInput = findAll(node("setup-groups"), (n) => n.id === "secret-tmdb")[0];
  keyInput.value = "half-typed-key";
  const keyForm = findAll(node("setup-groups"), (n) => n.className === "secret-form")[0];
  keyForm.dispatch("submit", { preventDefault() {} });
  await settle();
  assertCleared("after the 401");
  assert.equal(findAll(node("setup-groups"), (n) => n.id === "secret-tmdb")[0].value, "half-typed-key");
  for (const reply of ["status", "addons", "libraries", "validate", "verify"]) late[reply]();
  await settle();
  assertCleared("after the late replies");

  // The public status can be first to say that the token is gone.
  await loadEverything();
  state.expired = true;
  await remote.api.loadSetupStatus({ silent: true });
  await settle();
  assertCleared("after the status reply");
});

test("GHSA-c28x review: a late 401 from before the unlock leaves the unlocked page alone", async () => {
  const state = { expired: false, hold: null };
  const { connect, remote, node, late, button, unlock } = protectedSetupFixture("f".repeat(64), state);
  await connect();
  remote.api.openSetupSheet("setup");
  await settle();

  state.hold = ["validate"];
  button("Test").dispatch("click");
  await settle();
  state.hold = null;
  await unlock();
  assert.equal(node("toast-text").textContent, "Brain settings unlocked");
  late.validate();
  await settle();
  assert.equal(node("toast-text").textContent, "Brain settings unlocked");
  assert.equal(remote.api.setupView.unlocked, true);
  assert.equal(node("setup-token-gate").hidden, true);
  assert.doesNotMatch(lockFixtureText(node("setup-groups")), /Unlock Brain settings/);
  assert.equal(Boolean(button("Test").disabled), false, "Test is ready to use again");
});

test("GHSA-c28x review: a late 401 frees the Save & Verify button that an unlock rebuilt", async () => {
  const state = { expired: false, hold: null };
  const { connect, remote, node, late, unlock } = protectedSetupFixture("a1".repeat(32), state);
  await connect();
  remote.api.openSetupSheet("setup");
  await settle();
  const find = (pred) => findAll(node("setup-groups"), pred)[0];
  const keyForm = () => find((n) => n.className === "secret-form");
  const saveButton = () => findAll(keyForm(), (n) => n.type === "submit")[0];

  state.hold = ["secrets"];
  const before = saveButton();
  find((n) => n.id === "secret-tmdb").value = "old-key";
  keyForm().dispatch("submit", { preventDefault() {} });
  await settle();
  state.hold = null;
  await unlock();
  assert.notEqual(saveButton(), before, "the unlock rebuilt the card");
  assert.equal(saveButton().disabled, true);

  const input = find((n) => n.id === "secret-tmdb");
  input.value = "typed-after-unlock";
  late.secrets();
  await settle();
  assert.equal(saveButton().disabled, false);
  assert.match(lockFixtureText(saveButton()), /Save & Verify/);
  assert.equal(saveButton().getAttribute("aria-busy"), null);
  assert.equal(find((n) => n.id === "secret-tmdb").value, "typed-after-unlock");
  assert.equal(node("toast-text").textContent, "Brain settings unlocked");
});

test("Issue #39: same-viewer policy_rev change invalidates phone caches without disrupting unrelated edits or playback prefs", async () => {
  const KID_ID = "profile:maya-rev";
  let kidRev = 1;
  let kidName = "Maya";
  let kidCeiling = "pg";
  let browseHits = 0;
  let continueHits = 0;
  let prefsHits = 0;

  const currentRoster = () => ({
    active_id: KID_ID,
    default_id: KID_ID,
    room_rev: 1,
    active_restricted: kidCeiling !== null,
    profiles: [
      { id: "household", name: "Everyone", avatar: "initials", color: "oxblood", source_matching: "balanced", audio_mode: "sub", policy_rev: 0 },
      {
        id: KID_ID,
        name: kidName,
        avatar: "star",
        color: "ochre",
        source_matching: "balanced",
        audio_mode: "sub",
        is_kids: kidCeiling !== null,
        max_maturity: kidCeiling,
        unrated_policy: kidCeiling !== null ? "allow_in_allowed_libraries" : "allow",
        policy_rev: kidRev,
      },
      { id: "guest", name: "Guest night", avatar: "moon", color: "teal", source_matching: "balanced", audio_mode: "sub", policy_rev: 0 },
    ],
  });

  const { connect, remote, node } = profileFixture({
    "GET /api/v1/profiles": () => [200, currentRoster()],
    "GET /api/v1/playback/prefs": () => {
      prefsHits++;
      return [200, { rev: 2, audio_lang: "ja", subtitle_lang: "en" }];
    },
    "GET /api/v1/discovery": () => {
      browseHits++;
      return [200, { categories: [{ id: "movies", label: "Movies", feeds: [{ id: "movies_trending", label: "Trending" }] }] }];
    },
    "GET /api/v1/feed/movies_trending": () => [
      200,
      { items: [{ id: `movie:${kidRev}`, title: `Movie ${kidRev}` }], has_more: false },
    ],
    "GET /api/v1/home": () => {
      continueHits++;
      return [200, { rails: [] }];
    },
  }, {
    roster: currentRoster(),
    devices: [{ ...TV, audience: { kind: "viewer", name: kidName, profile_id: KID_ID }, now_playing: null }],
  });

  await connect();
  node("mode-browse").dispatch("click");
  await settle();
  const browseBefore = browseHits;
  const continueBefore = continueHits;
  const prefsBefore = prefsHits;
  assert.ok(browseBefore >= 1);

  // Unrelated name edit with identical policy_rev: does not invalidate/reload Browse or Continue.
  kidName = "Maya B";
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(browseHits, browseBefore, "name edit without policy_rev change must not reload Browse");
  assert.equal(continueHits, continueBefore, "name edit without policy_rev change must not reload Continue");

  // Tightening same viewer (policy_rev 1 -> 2): clears stale search/resume UI and reloads Browse & Continue
  // while keeping profile-editor open and preserving playbackPrefs.
  node("search-sheet").showModal();
  node("search-input").value = "Matrix";
  node("results").textContent = "Stale Search Result";
  node("resume-sheet").showModal();
  node("profile-editor").showModal();
  kidCeiling = "g";
  kidRev = 2;
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(browseHits, browseBefore + 1, "policy_rev bump must reload Browse");
  assert.equal(continueHits, continueBefore + 1, "policy_rev bump must reload Continue");
  assert.equal(prefsHits, prefsBefore, "policy_rev bump must preserve playbackPrefs");
  assert.equal(node("search-sheet").open, false, "policy_rev bump must close stale search sheet");
  assert.equal(node("search-input").value, "", "policy_rev bump must clear stale search query");
  assert.equal(node("resume-sheet").open, false, "policy_rev bump must close stale resume sheet");
  assert.equal(node("profile-editor").open, true, "same-viewer policy edit must keep profile-editor intact");
  node("profile-editor").close();

  // Loosening same viewer (policy_rev 2 -> 3): reloads Browse & Continue again.
  kidCeiling = null;
  kidRev = 3;
  remote.socket.receive({ type: "profiles_changed" });
  await settle();
  assert.equal(browseHits, browseBefore + 2, "loosening policy_rev must reload Browse");
  assert.equal(continueHits, continueBefore + 2, "loosening policy_rev must reload Continue");
});

test("Poster size and blur unwatched episodes preferences persist and sync cleanly", async () => {
  const posted = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url, init = {}) => {
      const path = String(url);
      if (path === "/api/v1/playback/prefs") {
        if (init.method === "POST") {
          const body = JSON.parse(init.body);
          posted.push(body);
          return jsonReply(200, { ...body, rev: posted.length });
        }
        return jsonReply(200, { blur_unwatched_episodes: false, rev: 0 });
      }
      return jsonReply(200, {});
    },
  });
  const { api, sandbox } = remote;

  // Poster size defaults to regular (no data-poster-size attribute), toggles to compact, and persists locally.
  assert.equal(api.posterSizeView, "regular");
  assert.equal(sandbox.document.documentElement.dataset.posterSize, undefined);
  api.applyPosterSize("compact", { persist: true, render: true });
  assert.equal(api.posterSizeView, "compact");
  assert.equal(sandbox.document.documentElement.dataset.posterSize, "compact");
  assert.equal(sandbox.localStorage.getItem("velvet.posterSize"), "compact");
  assert.match(remote.elementById("pref-poster-size-desc").textContent, /Smaller posters/i);

  // Unknown poster size falls back to regular and clears data-poster-size.
  api.applyPosterSize("giant", { persist: true, render: true });
  assert.equal(api.posterSizeView, "regular");
  assert.equal(sandbox.document.documentElement.dataset.posterSize, undefined);
  assert.equal(sandbox.localStorage.getItem("velvet.posterSize"), "regular");

  // Reloading with preset compact restores compact mode on boot.
  const presetCompact = loadRemoteHelpers({ dom: true, preset: { "velvet.posterSize": "compact" } });
  assert.equal(presetCompact.api.posterSizeView, "compact");
  assert.equal(presetCompact.sandbox.document.documentElement.dataset.posterSize, "compact");

  // Blur unwatched episodes syncs through /api/v1/playback/prefs.
  await api.loadPlaybackPrefs();
  assert.equal(api.playbackPrefsView.blur_unwatched_episodes, false);
  await api.patchPlaybackPrefs({ blur_unwatched_episodes: true });
  assert.equal(posted.length, 1);
  assert.equal(posted[0].blur_unwatched_episodes, true);
  assert.equal(api.playbackPrefsView.blur_unwatched_episodes, true);

  // Markup and CSS hooks are wired.
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(html, /id="pref-poster-size"[\s\S]*data-poster-size="regular"[\s\S]*data-poster-size="compact"/);
  assert.match(html, /id="pref-blur-unwatched"[^>]*data-pref-bool="blur_unwatched_episodes"/);
  assert.match(css, /:root\[data-poster-size="compact"\] \.poster-grid/);
});

test("Trakt Setup card shows app credentials when missing, upgrades Client-ID-only, and renders account info in Setup and Diagnostics", async () => {
  const findAll = (root, pred, out = []) => {
    if (!root) return out;
    if (pred(root)) out.push(root);
    for (const c of root.children || []) findAll(c, pred, out);
    return out;
  };
  const allText = (node) => [node.textContent || "", ...(node.children || []).map(allText)].join(" ");

  // 1) No app credentials configured yet: shows Client ID & Secret inputs up front + honest copy.
  let traktSlot = {
    slot: "trakt",
    label: "Trakt",
    role: "catalog",
    auth_mode: "oauth_device",
    configured: false,
    signed_in: false,
    app_credentials_configured: false,
  };
  const diagAccount = {
    username: "cinephile",
    name: "Maya Lin",
    slug: "cinephile",
    vip: true,
    private: false,
    joined_at: "2019-04-12T00:00:00Z",
    avatar_url: null,
  };
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const path = String(url);
      if (path === "/api/v1/setup/status") {
        return jsonReply(200, {
          needs_setup: false,
          require_auth: false,
          setup_token_required: false,
          setup_unlocked: true,
          slots: [
            { slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true },
            traktSlot,
          ],
        });
      }
      if (path.startsWith("/api/v1/diagnostics")) {
        return jsonReply(200, {
          version: "0.9.0",
          brain_name: "Living Room Brain",
          uptime_secs: 120,
          require_auth: false,
          needs_setup: false,
          ranker: "c11",
          plugins: [],
          slots: [
            { slot: "tmdb", label: "TMDb", role: "catalog", configured: true, status: "ok" },
            { slot: "trakt", label: "Trakt", role: "catalog", configured: true, status: "ok", account: diagAccount,
              runtime_health: { state: "rate_limited", retry_after_secs: 32 },
              subscription: { plan: "VIP", days_remaining: 6, quota_used_pct: 73 } },
          ],
          devices: [],
          recent_resolves: [],
          addons: [],
          adapters: [],
        });
      }
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
  });

  remote.api.openSetupSheet("setup");
  await settle();

  let traktCard = findAll(remote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  assert.ok(traktCard, "Trakt slot card rendered");
  const unconfiguredText = allText(traktCard);
  assert.match(unconfiguredText, /Catalog feeds, episode ratings, and Trakt account connection/);
  assert.doesNotMatch(unconfiguredText, /two-way scrobbling/i);
  const clientIdInput = findAll(traktCard, (n) => n.id === "trakt-client-id")[0];
  const clientSecretInput = findAll(traktCard, (n) => n.id === "trakt-client-secret")[0];
  assert.ok(clientIdInput, "Trakt Client ID input rendered up front when app_credentials_configured is false");
  assert.ok(clientSecretInput, "Trakt Client Secret input rendered up front when app_credentials_configured is false");

  // 2) Client-ID-only configured: shows Client ID saved status and Sign in with Trakt upgrade CTA.
  traktSlot = {
    slot: "trakt",
    label: "Trakt",
    role: "catalog",
    auth_mode: "oauth_device",
    configured: true,
    signed_in: false,
    app_credentials_configured: true,
  };
  await remote.api.loadSetupStatus();
  traktCard = findAll(remote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  const clientOnlyText = allText(traktCard);
  assert.match(clientOnlyText, /Client ID saved/);
  assert.match(clientOnlyText, /Sign in with Trakt/);

  // 3) Signed in with account info: renders account badge (monogram, name, @username, VIP, Member since 2019) and Sign out.
  traktSlot = {
    slot: "trakt",
    label: "Trakt",
    role: "catalog",
    auth_mode: "oauth_device",
    configured: true,
    signed_in: true,
    app_credentials_configured: true,
    account: diagAccount,
  };
  await remote.api.loadSetupStatus();
  traktCard = findAll(remote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  const accountEl = findAll(traktCard, (n) => n.className === "slot-account")[0];
  assert.ok(accountEl, "Trakt account card rendered when signed in");
  const accountText = allText(accountEl);
  assert.match(accountText, /\bC\b/);
  assert.match(accountText, /Maya Lin/);
  assert.match(accountText, /@cinephile/);
  assert.match(accountText, /VIP/);
  assert.match(accountText, /Member since 2019/);
  assert.match(allText(traktCard), /Sign out/);

  // 4) Diagnostics tab renders @username on Trakt provider status row.
  remote.api.setActiveSetupTab("diagnostics");
  await settle();
  const diagText = allText(remote.elementById("diag-content"));
  assert.match(diagText, /@cinephile/);
  assert.match(diagText, /rate limited · Retry in 32s · VIP · 6 days left · 73% used/);

  // 5) Sign out sends session_only: true so Client ID stays saved, and Replace on Client-ID-only opens manual entry.
  const secretPosts = [];
  const pollTimers = [];
  const pollPayload = { status: "authorized", account: null };
  const signOutRemote = loadRemoteHelpers({
    dom: true,
    globals: {
      setTimeout(fn, ms) {
        if (ms >= 2000) {
          pollTimers.push(fn);
          return pollTimers.length;
        }
        const t = setTimeout(fn, ms);
        t.unref?.();
        return t;
      },
      clearTimeout(id) {
        if (typeof id === "number" && id <= pollTimers.length) pollTimers[id - 1] = null;
        else clearTimeout(id);
      },
      setInterval() { return 0; },
      clearInterval() {},
    },
    fetchImpl: async (url, init = {}) => {
      const p = String(url);
      if (p === "/api/v1/setup/status") {
        return jsonReply(200, {
          needs_setup: false,
          require_auth: false,
          setup_token_required: false,
          setup_unlocked: true,
          slots: [
            { slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true },
            {
              slot: "trakt",
              label: "Trakt",
              role: "catalog",
              auth_mode: "oauth_device",
              configured: true,
              signed_in: true,
              app_credentials_configured: true,
              account: diagAccount,
            },
          ],
        });
      }
      if (p === "/api/v1/setup/secrets" && init.method === "POST") {
        secretPosts.push(JSON.parse(init.body));
        return jsonReply(200, { slot: "trakt", configured: true, persisted: true, needs_setup: false });
      }
      if (p === "/api/v1/setup/auth/trakt/start") {
        return jsonReply(200, {
          session_id: "sess-trakt-1",
          user_code: "ABCD-1234",
          verification_url: "https://trakt.tv/activate",
          expires_in_secs: 300,
          interval_secs: 2,
        });
      }
      if (p === "/api/v1/setup/auth/trakt/poll") {
        return jsonReply(200, pollPayload);
      }
      return jsonReply(200, { addons: [], libraries: [], adapters: [], plugins: [] });
    },
  });
  signOutRemote.api.openSetupSheet("setup");
  await settle();
  let card = findAll(signOutRemote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  // Reconnect as a new account whose lookup returns null must NOT announce the old @cinephile username.
  const reconnectBtn = findAll(card, (n) => n.textContent === "Reconnect")[0];
  reconnectBtn.dispatch("click");
  card = findAll(signOutRemote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  const oauthForm = findAll(card, (n) => n.className === "secret-form")[0];
  oauthForm.dispatch("submit", { preventDefault() {} });
  await settle();
  assert.ok(pollTimers.length > 0, "OAuth poll scheduled");
  await pollTimers.shift()();
  await settle();
  assert.doesNotMatch(signOutRemote.elementById("toast-text").textContent, /@cinephile/);

  // Sign out sends session_only: true.
  card = findAll(signOutRemote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  const signOutBtn = findAll(card, (n) => n.textContent === "Sign out")[0];
  signOutBtn.dispatch("click");
  card = findAll(signOutRemote.elementById("setup-groups"), (n) => n.dataset?.slot === "trakt")[0];
  const confirmSignOut = findAll(card, (n) => n.textContent === "Confirm sign out")[0];
  assert.ok(confirmSignOut, "Sign out confirmation button rendered");
  confirmSignOut.dispatch("click");
  await settle();
  assert.deepEqual(secretPosts[0], { slot: "trakt", clear: true, session_only: true });

  // CSS tokens for .slot-account use defined Velvet variables (no undefined --ink / --stone).
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  const accountBlock = css.slice(css.indexOf(".slot-account {"), css.indexOf("/* ---------- Connections:"));
  assert.doesNotMatch(accountBlock, /var\(--(ink|stone|surface-2|border-subtle)\b/);
});

test("Issue #39: Diagnostics sends Guardian token when unlocked and clears cached Trakt account and in-flight replies on lock", async () => {
  const sessionMap = new Map([["velvet.parental_token", "tok-guardian-diag"]]);
  const sessionMock = {
    getItem: (k) => (sessionMap.has(k) ? sessionMap.get(k) : null),
    setItem: (k, v) => sessionMap.set(k, String(v)),
    removeItem: (k) => sessionMap.delete(k),
  };
  let pendingUnlockedDiag = null;
  const diagHeaders = [];
  const { connect, remote, node, roster } = profileFixture({
    "POST /api/v1/profiles/lock": () => [200, { ok: true }],
    "GET /api/v1/setup/status": (_body, _calls, init) => {
      const unlocked = Boolean(init.headers?.["X-Velvet-Parental-Token"]);
      return [200, {
        brain_name: "Living Room Brain",
        needs_setup: false,
        setup_token_required: true,
        setup_unlocked: unlocked,
        slots: [
          {
            slot: "trakt",
            label: "Trakt",
            role: "scrobble",
            configured: true,
            signed_in: true,
            account: unlocked ? { username: "privateuser", name: "Private User" } : null,
          },
        ],
      }];
    },
    "GET /api/v1/diagnostics": (_body, _calls, init) => {
      const tok = init.headers?.["X-Velvet-Parental-Token"] || null;
      diagHeaders.push(tok);
      const reply = {
        version: "0.4.0",
        brain_name: "Living Room Brain",
        uptime_secs: 42,
        require_auth: false,
        needs_setup: false,
        ranker: "v2",
        plugins: [],
        devices: [],
        recent_resolves: [],
        builtin_scrapers: true,
        addons: [],
        adapters: [],
        slots: [
          {
            slot: "trakt",
            label: "Trakt",
            role: "scrobble",
            configured: true,
            status: "unchecked",
            account: tok ? { username: "privateuser", name: "Private User" } : null,
          },
        ],
      };
      if (tok && diagHeaders.length === 2) {
        return new Promise((resolve) => {
          pendingUnlockedDiag = () => resolve([200, reply]);
        });
      }
      return [200, reply];
    },
    "GET /api/v1/streams/lan/telemetry": () => [200, {}],
    "GET /api/v1/season-plans": () => [200, {}],
  }, { globals: { sessionStorage: sessionMock } });

  roster.parental_pin_configured = true;
  roster.parental_pin_length = 4;
  await connect();

  const textOf = (root) => {
    if (!root) return "";
    let out = root.textContent || "";
    for (const child of root.children || []) out += " " + textOf(child);
    return out;
  };

  // Open Setup -> Diagnostics while unlocked: token is attached and @privateuser renders.
  remote.api.openSetupSheet("diagnostics");
  await settle();
  assert.equal(diagHeaders[0], "tok-guardian-diag");
  assert.match(textOf(node("diag-content")), /@privateuser/);

  // Start a second unlocked probe, then lock before it resolves: stale unlocked reply must be discarded
  // and the locked Diagnostics reload must omit @privateuser without falsely unlocking Setup.
  node("diag-probe").dispatch("click");
  await settle();
  assert.ok(pendingUnlockedDiag, "second unlocked diagnostics request is in flight");

  await remote.api.lockParentalControls();
  await settle();
  pendingUnlockedDiag();
  await settle();

  assert.equal(diagHeaders.at(-1), null, "locked Diagnostics reload must not attach Guardian token");
  assert.doesNotMatch(textOf(node("diag-content")), /@privateuser/, "locked Diagnostics UI must omit Trakt account");
  assert.equal(node("setup-parental-gate").hidden, false, "locked Diagnostics load must keep Setup Guardian gate visible");
});

test("Preferences parity: Hide watched filters Browse walls but keeps History/Saved, and Reset phone preferences uses two-tap confirmation", async () => {
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const p = String(url);
      if (p.includes("/api/v1/feed/trending_movies")) {
        return jsonReply(200, {
          items: [
            { id: "movie:10", title: "Watched Film", year: 2020, kind: "movie", progress: { watched: true } },
            { id: "movie:20", title: "Fresh Film", year: 2024, kind: "movie", progress: { watched: false } },
          ],
          has_more: false,
        });
      }
      if (p.includes("/api/v1/feed/history_movies")) {
        return jsonReply(200, {
          items: [{ id: "movie:10", title: "Watched Film", year: 2020, kind: "movie", progress: { watched: true } }],
          has_more: false,
        });
      }
      return jsonReply(200, {});
    },
  });
  const { api } = remote;
  await api.loadFeed("trending_movies");

  const grid = remote.elementById("browse-grid");
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:10", "movie:20"]);

  // Enable Hide watched -> watched film disappears on Trending, but History still shows it.
  remote.elementById("pref-hide-watched").dispatch("click");
  await settle(25);
  assert.equal(api.hideWatched, true);
  assert.equal(remote.elementById("pref-hide-watched").getAttribute("aria-checked"), "true");
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:20"]);

  await api.loadFeed("history_movies");
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:10"]);

  // Change local prefs, then two-tap Reset phone preferences -> restores defaults.
  api.setDefaultFelt("bottle", { persist: true });
  api.applyPosterSize("compact", { persist: true, render: true });
  assert.equal(api.dyeView.defaultFelt, "bottle");

  const resetBtn = remote.elementById("pref-reset-local");
  resetBtn.dispatch("click");
  assert.equal(resetBtn.dataset.armed, "true");
  assert.equal(resetBtn.textContent, "Confirm reset");
  assert.equal(api.dyeView.defaultFelt, "bottle", "first tap only arms confirmation");

  resetBtn.dispatch("click");
  await settle(20);
  assert.equal(resetBtn.dataset.armed, "false");
  assert.equal(api.dyeView.defaultFelt, "oxblood");
  assert.equal(api.hideWatched, false);
});

test("Mode bar keeps a thin 2px selection indicator at every viewport size", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const rules = [...css.matchAll(/\.modebar::before\s*\{([^}]*)\}/g)].map(([, body]) => body);
  assert.ok(rules.length > 0, "Mode bar selection indicator must exist");
  assert.match(rules[0], /(?:^|;)\s*top:\s*0\s*;/);
  assert.match(rules[0], /(?:^|;)\s*height:\s*2px\s*;/);
  for (const body of rules.slice(1)) {
    assert.doesNotMatch(body, /(?:^|;)\s*(?:top|bottom|inset[\w-]*|(?:min-)?(?:height|block-size)):/,
      "Responsive styles must not move or stretch the selection indicator over the active tab");
  }
});

test("Switching viewer resets personal rails and reloads Browse when the page has no ready rail", async () => {
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const pageIds = new Set([...html.matchAll(/\sid="([^"]+)"/g)].map(([, id]) => id));
  assert.equal(pageIds.has("continue-rail"), true);
  assert.equal(pageIds.has("ready-rail"), false);
  let browseHits = 0;
  const { connect, remote, node, setRoom } = profileFixture({
    "GET /api/v1/discovery": () => {
      browseHits++;
      return [200, { categories: [] }];
    },
  });
  await connect(ALEX_AUDIENCE);
  node("mode-browse").dispatch("click");
  await settle();
  const before = browseHits;
  node("continue-rail").hidden = false;
  // The fixture invents any element asked for; answer like the real page instead.
  remote.sandbox.document.getElementById = (id) => (pageIds.has(id) ? node(id) : null);
  setRoom(null);
  await settle();
  assert.equal(node("continue-rail").hidden, true);
  assert.equal(browseHits, before + 1, "the new viewer's Browse must load after the reset");
});

test("Interface Lineage sweep: one-felt discipline, edge-to-edge pad, precision seek ruler, tuning band, and expanding swatch book", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");

  // Play/Pause wears the same dyed felt as the Velvet Pad (BRAND-LANGUAGE.md 6.4) and stays a true circle; the Modebar never does.
  const felt = (selector) => css.match(new RegExp(`${selector}\\s*\\{[^}]*background-image:([^;]*);`, "s"))?.[1].replace(/\s+/g, " ").trim();
  assert.match(felt("\\.velvet-pad"), /--felt-wool-tile.*--dye-sheen.*--dye-with.*--dye-against/);
  assert.equal(felt("\\.round-button\\.primary"), felt("\\.velvet-pad"), "Play/Pause is cut from the same felt as the pad");
  for (const [, body] of css.matchAll(/\.round-button\.primary \{([^}]*)\}/g)) {
    assert.equal(/(?<!-)width: (\d+px)/.exec(body)?.[1], /(?<!-)height: (\d+px)/.exec(body)?.[1], "Play/Pause stays round");
  }
  assert.doesNotMatch(css, /\.modebar::before\s*\{[^}]*--dye-against/s, "Modebar indicator must stay Quiet Champagne filament, never dyed felt");

  // Two-Axis Precision Seek Ruler, Radio Tuning Band, and Expanding Fabric Swatch Book markup hooks exist.
  assert.match(html, /class="seek-ruler seek-ruler-band"[^>]*id="watch-scrub-ruler"/);
  assert.match(html, /id="shelf-chips-wrap"[\s\S]*class="tuning-needle"/);
  assert.match(css, /\.felt-swatch\[aria-checked="true"\]\s*\{\s*flex:\s*2\.6/);

  // Collapsible Preferred language disclosure toggles cleanly in JS.
  const remote = loadRemoteHelpers({ dom: true });
  const row = remote.elementById("pref-sub-lang-row");
  const toggle = remote.elementById("pref-sub-lang-toggle");
  toggle.dispatch("click");
  assert.equal(row.dataset.expanded, "true");
  assert.equal(toggle.getAttribute("aria-expanded"), "true");
  toggle.dispatch("click");
  assert.equal(row.dataset.expanded, "false");
  assert.equal(toggle.getAttribute("aria-expanded"), "false");
});

test("unsaving a title while viewing a radar_* feed removes the tile immediately", async () => {
  const { remote, connect, node } = profileFixture({
    "GET /api/v1/radar": () => [200, {
      items: [{
        media_id: MATRIX.id,
        kind: "movie",
        title: MATRIX.title,
        mode: "copy",
        state: "waiting",
        confidence: "none",
        newly_ready: false,
        revision: "rev-w1",
        summary: "Waiting",
      }],
    }],
    "GET /api/v1/feed/radar_all": () => [200, {
      feed: "radar_all",
      page: 1,
      has_more: false,
      items: [{ ...MATRIX, saved: true }],
    }],
  });
  await connect(ALEX_AUDIENCE);
  remote.api.setMode("browse");
  await remote.api.loadFeed("radar_all");
  await settle();
  assert.deepEqual(node("browse-grid").children.map((li) => li.dataset.id), [MATRIX.id]);

  remote.socket.receive({ type: "saved_changed", viewer_id: ALEX.id, media_id: MATRIX.id, saved: false });
  assert.deepEqual(node("browse-grid").children.map((li) => li.dataset.id), []);
  assert.equal(node("browse-status").textContent, "Nothing waiting on Release Radar.");
});

test("reception ledger, opt-in community reviews, spoiler curtain, and series fold", async () => {
  const SECRET_SPOILER = "Feyd duel strips the score completely.";
  const INLINE_SPOILER = "Frieren walks north.";
  let reviewsEnabled = false;
  let rev = 0;

  const RECEPTION_MOVIE = () => ({
    media_id: "movie:693134",
    scores_configured: true,
    reviews_enabled: reviewsEnabled,
    scores: {
      observed_at: new Date().toISOString(),
      items: [
        { source: "rt_critics", tier: "critics", value: 92, scale: "percent", votes: 458, thin: false },
        { source: "metacritic", tier: "critics", value: 79, scale: "out_of_100", votes: 62, thin: false },
        { source: "ebert", tier: "critics", value: 3.5, scale: "out_of_4", votes: 1, thin: true },
        { source: "imdb", tier: "audience", value: 8.5, scale: "out_of_10", votes: 580000, thin: false },
        { source: "letterboxd", tier: "audience", value: 4.4, scale: "out_of_5", votes: 2100000, thin: false },
      ],
    },
    reviews: reviewsEnabled ? {
      observed_at: new Date().toISOString(),
      sources: ["trakt", "tmdb", "anilist"],
      quick_takes: [
        {
          id: "trakt:1",
          tier: "quick_take",
          source: "trakt",
          author: "sandwalker",
          body: "Villeneuve shoots the worm ride like a liturgy.",
          rating: 10,
          rating_scale: "out_of_10",
          likes: 1284,
          spoiler: false,
          spoiler_checked: true,
          word_count: 8,
        },
        {
          id: "trakt:2",
          tier: "quick_take",
          source: "trakt",
          author: "arrakis_dawn",
          body: SECRET_SPOILER,
          rating: 9,
          rating_scale: "out_of_10",
          likes: 962,
          spoiler: true,
          spoiler_checked: true,
          word_count: 6,
        },
      ],
      full_reviews: [
        {
          id: "tmdb:r1",
          tier: "full_review",
          source: "tmdb",
          author: "cinema_notes",
          body: "Staggering sound design from start to finish.",
          rating: 8,
          rating_scale: "out_of_10",
          spoiler: false,
          spoiler_checked: false,
          word_count: 7,
        },
        {
          id: "anilist:full:9",
          tier: "full_review",
          source: "anilist",
          author: "kuro_k",
          body: "Quiet hallway — especially when ~!Frieren walks north.!~",
          segments: [
            { kind: "text", text: "Quiet hallway — especially when " },
            { kind: "spoiler", text: INLINE_SPOILER },
          ],
          rating: 92,
          rating_scale: "out_of_100",
          likes: 164,
          spoiler: false,
          spoiler_checked: true,
          word_count: 8,
        },
      ],
    } : null,
  });

  const { remote, connect, node } = profileFixture({
    "GET /api/v1/reception/settings": () => [200, { reviews_enabled: reviewsEnabled, rev }],
    "POST /api/v1/reception/settings": (body) => {
      reviewsEnabled = Boolean(body?.reviews_enabled);
      rev += 1;
      return [200, { reviews_enabled: reviewsEnabled, rev }];
    },
    "GET /api/v1/media/movie%3A693134/reception": () => [200, RECEPTION_MOVIE()],
    "GET /api/v1/media/series%3A95396/reception": () => [200, { ...RECEPTION_MOVIE(), media_id: "series:95396" }],
    "GET /api/v1/media/movie%3A693134": () => [200, {
      id: "movie:693134", kind: "movie", title: "Dune: Part Two", year: 2024,
      runtime_mins: 166, rating: 8.1, rating_source: "tmdb", genres: ["Sci-Fi"], overview: "Arrakis.",
    }],
    "GET /api/v1/media/movie%3A693134/connections": () => [200, []],
    "GET /api/v1/series/95396": () => [200, {
      item: { id: "series:95396", kind: "series", title: "Severance", year: 2022, rating: 8.4, rating_source: "tmdb", genres: ["Drama"], overview: "Lumon." },
      seasons: [{ season_number: 1, episode_count: 1 }],
      episodes: [],
    }],
    "GET /api/v1/media/series%3A95396/connections": () => [200, []],
  });

  const collectText = (el) => {
    if (!el) return "";
    let out = el.textContent || "";
    for (const c of el.children || []) out += " " + collectText(c);
    return out;
  };

  await connect(ALEX_AUDIENCE);
  await remote.api.loadReceptionPrefs();
  assert.equal(remote.api.receptionView().reviewsEnabled, false);
  assert.equal(node("setup-reception").hidden, false);
  assert.equal(node("setup-reviews").getAttribute("aria-checked"), "false");

  // 1. Open movie while reviews are OFF: MDBList scores appear and drop duplicate header score; reviews stay hidden.
  const dune = remote.api.titleFromItem({
    id: "movie:693134", kind: "movie", title: "Dune: Part Two", year: 2024,
    runtime_mins: 166, rating: 8.1, rating_source: "tmdb", genres: ["Sci-Fi"], overview: "Arrakis.",
  });
  remote.api.openTitle(dune);
  await settle(20);
  assert.equal(node("title-scores-wrap").hidden, false);
  assert.ok(!node("title-meta").textContent.includes("TMDb"), "duplicate TMDb score omitted when MDBList ledger is active");
  assert.equal(node("title-reviews").hidden, true);
  assert.equal(node("title-reviews-fold").hidden, true);

  // Expand Counts drawer in place.
  assert.equal(node("title-scores-counts").hidden, true);
  node("title-scores").dispatch("click");
  assert.equal(node("title-scores").getAttribute("aria-expanded"), "true");
  assert.equal(node("title-scores-counts").hidden, false);
  assert.match(collectText(node("title-scores-counts")), /Letterboxd · Community\s+\(2\.1M\)/);

  // 2. Opt in to community reviews: Film renders 2 Quick Takes inline with spoiler completely absent from DOM.
  await remote.api.setReviewsEnabled(true);
  await settle(20);
  assert.equal(node("setup-reviews").getAttribute("aria-checked"), "true");
  assert.equal(node("title-reviews").hidden, false);
  assert.equal(node("title-reviews-fold").hidden, true);
  const takesDomBefore = collectText(node("title-takes-list"));
  assert.match(takesDomBefore, /Villeneuve shoots the worm ride/);
  assert.ok(!takesDomBefore.includes(SECRET_SPOILER), "spoiler body must stay out of DOM before reveal");

  // Keyboard Enter on spoiler curtain reveals it immediately.
  const findFirst = (el, pred) => {
    if (!el) return null;
    if (pred(el)) return el;
    for (const c of el.children || []) {
      const hit = findFirst(c, pred);
      if (hit) return hit;
    }
    return null;
  };
  const curtain = findFirst(node("title-takes-list"), (el) => el.className === "spoiler-curtain");
  assert.ok(curtain, "pressed-felt spoiler curtain renders");
  assert.equal(curtain.dataset.noDrag, "true");
  curtain.dispatch("keydown", { key: "Enter", preventDefault() {} });
  assert.ok(collectText(node("title-takes-list")).includes(SECRET_SPOILER), "Enter reveals spoiler");

  // 3. Open nested #reviews-sheet: TMDb carries Not spoiler-checked; AniList inline spoiler chip hides text until tap.
  node("title-reviews-door").dispatch("click");
  assert.equal(node("reviews-sheet").open, true);
  const sheetBefore = collectText(node("reviews-sheet-list"));
  assert.match(sheetBefore, /TMDb · Not spoiler-checked/);
  assert.ok(!sheetBefore.includes(INLINE_SPOILER), "AniList inline spoiler text stays hidden before tap");
  const inlineChip = findFirst(node("reviews-sheet-list"), (el) => el.className === "inline-spoiler-chip");
  assert.ok(inlineChip, "inline spoiler chip renders");
  inlineChip.dispatch("click");
  assert.ok(collectText(node("reviews-sheet-list")).includes(INLINE_SPOILER), "tapping inline spoiler reveals span");

  // 4. Closing title sheet resets revealed spoilers and closes #reviews-sheet.
  node("title-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 15));
  await settle();
  assert.equal(node("reviews-sheet").open, false);
  assert.equal(remote.api.receptionView().revealedCount, 0);

  // 5. Series collapses reviews into #title-reviews-fold so Episodes stay near the fold.
  const sev = remote.api.titleFromItem({
    id: "series:95396", kind: "series", title: "Severance", year: 2022,
    rating: 8.4, rating_source: "tmdb", genres: ["Drama"], overview: "Lumon.",
  });
  remote.api.openTitle(sev);
  await settle(20);
  assert.equal(node("title-reviews").hidden, true);
  assert.equal(node("title-reviews-fold").hidden, false);
  assert.match(node("title-reviews-fold-summary").textContent, /2 takes · 2 full/);

  // 6. Remote WS turning community reviews off hides them immediately.
  remote.socket.receive({ type: "reception_prefs", reviews_enabled: false, rev: rev + 1 });
  assert.equal(remote.api.receptionView().reviewsEnabled, false);
  assert.equal(node("title-reviews-fold").hidden, true);
  assert.equal(node("setup-reviews").getAttribute("aria-checked"), "false");
});

const ADDON_LISTS = {
  id: "lists", name: "Lists", origin: "https://lists.example.com", status: "ok",
  catalogs: [
    { key: "movie:top", name: "Top Movies", section: "movies", enabled: true, url: "https://secret.example.com" },
    { key: "series:mdblist:12", name: "Hot Series", section: "tv", enabled: false },
    { key: "anime:cours", name: "", section: "anime", enabled: false },
    { key: "movie:top", name: "Duplicate", section: "movies", enabled: true },
    { key: "movie:../../x", name: "Bad key", section: "movies", enabled: true },
    { key: "channel:live", name: "Unknown section", section: "channels", enabled: true },
    null,
  ],
};
const SETUP_READY = {
  needs_setup: false, setup_token_required: false, setup_unlocked: true, scraper_plugin_installed: true,
  slots: [{ slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true }],
};

test("addon catalogs render as checkboxes, save the full pick, and roll back when the brain refuses", async () => {
  let refuse = null;
  const { api, remote, calls } = sourcesRemote({
    "GET /api/v1/setup/status": () => jsonReply(200, SETUP_READY),
    "GET /api/v1/setup/addons": () => jsonReply(200, { builtin_scrapers: true, max_addons: 16, addons: [
      ADDON_LISTS,
      { ...ADDON_LISTS, id: "host", name: "Host lists", managed_on_host: true },
      { id: "aio", name: "AIOStreams", status: "ok" },
    ] }),
    "POST /api/v1/setup/addons": (body) => {
      if (refuse) return refuse;
      const catalogs = ADDON_LISTS.catalogs.filter(Boolean).map((c) => ({ ...c, enabled: body.catalogs.includes(c.key) }));
      return jsonReply(200, { id: body.id, persisted: true, addon: { ...ADDON_LISTS, status: "unchecked", catalogs } });
    },
  });
  api.openSetupSheet("setup");
  await settle();
  const section = findAll(remote.elementById("setup-groups"), (node) => node.id === "addon-section")[0];
  const [lists, host, aio] = byClass(section, "addon-card");
  for (const node of [section, lists, host, aio]) node.isConnected = true; // the stub DOM never sets it
  const boxes = (card) => findAll(card, (node) => node.type === "checkbox");
  const state = (card) => plain(boxes(card).map((b) => [b.dataset.action, b.checked, b.disabled]));

  assert.deepEqual(state(lists), [
    ["catalog:movie:top", true, false],
    ["catalog:series:mdblist:12", false, false],
    ["catalog:anime:cours", false, false],
  ]);
  const text = textOf(lists);
  for (const shown of ["Catalogs on Lists", "1 of 3", "Top Movies", "Hot Series", "anime:cours"]) {
    assert.ok(text.includes(shown), shown);
  }
  assert.deepEqual(plain(byClass(lists, "addon-catalogs-heading").map((h) => h.textContent)), ["Movies", "Series", "Anime"]);
  assert.equal(byClass(byClass(lists, "addon-catalogs")[0], "slot-tag").length, 0, "headings instead of a pill per row");
  assert.doesNotMatch(text, /secret\.example|Duplicate|Bad key|Unknown section/);
  assert.ok(boxes(host).length === 3 && boxes(host).every((b) => b.disabled), "host-managed picks are read-only");
  assert.equal(boxes(aio).length, 0);

  // Tick a second one: it shows at once, the whole pick is sent, and nothing locks while it saves.
  const tick = (index, on) => {
    const box = boxes(lists)[index];
    box.checked = on;
    box.dispatch("change");
  };
  const savingRows = () => plain(byClass(lists, "profile-library-item").map((row) => row.dataset.saving));
  tick(1, true);
  assert.ok(boxes(lists).every((b) => !b.disabled));
  assert.deepEqual(savingRows(), ["false", "true", "false"], "only the ticked row says it is saving");
  assert.match(textOf(lists), /2 of 3/);
  await settle();
  assert.deepEqual(savingRows(), ["false", "false", "false"]);
  const posts = () => calls.filter((c) => c.method === "POST" && c.url === "/api/v1/setup/addons").map((c) => c.body);
  assert.deepEqual(plain(posts()), [{ id: "lists", catalogs: ["movie:top", "series:mdblist:12"], validate: false }]);
  assert.deepEqual(state(lists).map((row) => row.slice(1)), [[true, false], [true, false], [false, false]]);
  assert.match(textOf(lists), /2 of 3/);
  assert.match(textOf(lists), /Connected|Verified|Ready|OK/i, "saving shelves does not reset the addon's own status");

  // Untick all: an explicit empty list, not "no choice".
  tick(0, false);
  await settle();
  tick(1, false);
  await settle();
  assert.deepEqual(plain(posts().at(-1).catalogs), []);
  assert.match(textOf(lists), /0 of 3/);

  // Refused: the box un-ticks, and why is said right under the heading and in a toast.
  refuse = jsonReply(500, { code: "INTERNAL", error: "could not update addons" });
  const note = byClass(lists, "addon-catalogs-error")[0];
  const scrolls = [];
  note.scrollIntoView = (options) => scrolls.push(options);
  tick(2, true);
  assert.deepEqual(state(lists)[2], ["catalog:anime:cours", true, false]);
  await settle();
  assert.deepEqual(state(lists)[2], ["catalog:anime:cours", false, false]);
  assert.match(textOf(note), /could not update addons/);
  assert.equal(note.children[0].getAttribute("role"), "alert");
  assert.ok(byClass(lists, "addon-catalogs")[0].contains(note));
  assert.deepEqual(plain(scrolls), [{ block: "nearest" }]);
  assert.match(remote.elementById("toast-text").textContent, /could not update addons/);
  // The next tick clears it.
  refuse = null;
  tick(2, true);
  assert.equal(textOf(note), "");
  await settle();
  tick(2, false);
  await settle();

  // A lapsed setup session asks for the token instead of printing an error on the card.
  refuse = jsonReply(401, { code: "SETUP_TOKEN_REQUIRED", error: "setup token required" });
  tick(2, true);
  await settle();
  assert.equal(remote.elementById("setup-token-gate").hidden, false);
  assert.doesNotMatch(textOf(section), /setup token required/);
});

/** An addon section with `addons`, and saves that wait until the test answers them. */
async function catalogCards(addons, routes = {}) {
  const saves = [];
  const { api, remote, calls } = sourcesRemote({
    "GET /api/v1/setup/status": () => jsonReply(200, SETUP_READY),
    "GET /api/v1/setup/addons": () => jsonReply(200, { addons }),
    "POST /api/v1/setup/addons": (body) => new Promise((answer) => {
      const addon = addons.find((a) => a.id === body.id);
      saves.push({
        picked: plain(body.catalogs),
        ok: () => answer(jsonReply(200, {
          id: body.id, addon: { ...addon, catalogs: addon.catalogs.map((c) => ({ ...c, enabled: body.catalogs.includes(c.key) })) },
        })),
        fail: (status = 500) => answer(jsonReply(status, { code: "INTERNAL", error: "disk is full" })),
      });
    }),
    ...routes,
  });
  api.openSetupSheet("setup");
  await settle();
  const section = findAll(remote.elementById("setup-groups"), (node) => node.id === "addon-section")[0];
  section.isConnected = true;
  const cards = byClass(section, "addon-card");
  for (const card of cards) card.isConnected = true;
  const box = (key) => findAll(section, (node) => node.dataset?.action === `catalog:${key}`)[0];
  const tick = (key, on) => {
    const node = box(key);
    node.focus();
    node.checked = on;
    node.dispatch("change");
    return node;
  };
  const on = () => plain(findAll(section, (node) => node.type === "checkbox" && node.checked).map((node) => node.dataset.action.slice(8)));
  return { api, remote, calls, section, cards, saves, box, tick, on };
}
const catalogsNamed = (count, enabled = []) => Array.from({ length: count }, (_, i) => ({
  key: `movie:c${i}`, name: `Catalog ${i}`, section: ["movies", "tv", "anime"][i % 3], enabled: enabled.includes(i),
}));

test("rapid catalog ticks are kept, sent as one follow-up save, and never lose focus", async () => {
  const { remote, saves, tick, on } = await catalogCards([{ id: "lists", name: "Lists", status: "ok", catalogs: catalogsNamed(4) }]);
  const first = tick("movie:c0", true);
  assert.equal(saves.length, 1);
  assert.equal(remote.focused(), first);
  tick("movie:c1", true);
  tick("movie:c2", true);
  tick("movie:c1", false);
  const last = tick("movie:c3", true);
  assert.equal(saves.length, 1, "further ticks wait for the save under way");
  assert.deepEqual(on().sort(), ["movie:c0", "movie:c2", "movie:c3"]);

  saves[0].ok();
  await settle();
  assert.deepEqual(saves.map((s) => s.picked), [["movie:c0"], ["movie:c0", "movie:c2", "movie:c3"]]);
  assert.equal(on().length, 3, "the first answer does not undo the newer ticks");
  assert.equal(remote.focused(), last);
  saves[1].ok();
  await settle();
  assert.equal(on().length, 3);
  assert.equal(saves.length, 2);
  assert.equal(remote.focused(), last);

  // Put back while the save is on its way: the final pick is what the brain hears last.
  tick("movie:c0", false);
  tick("movie:c0", true);
  saves[2].ok();
  await settle();
  assert.deepEqual(saves[3].picked, ["movie:c0", "movie:c2", "movie:c3"]);
  // The brain fell over: back to what it last confirmed, which is the pick without c0.
  saves[3].fail();
  await settle();
  assert.equal(on().length, 2);
  assert.match(remote.elementById("toast-text").textContent, /disk is full/);
});

test("an addon list read before a pick was saved cannot undo it", async () => {
  const addons = [{ id: "lists", name: "Lists", status: "ok", catalogs: catalogsNamed(3) }];
  const reads = [];
  let hold = false;
  const { api, saves, tick, on, calls } = await catalogCards(addons, {
    "GET /api/v1/setup/addons": () => {
      const old = jsonReply(200, structuredClone({ addons }));
      return hold ? new Promise((answer) => reads.push(() => answer(old))) : old;
    },
  });
  const listings = () => calls.filter((c) => c.method === "GET" && c.url === "/api/v1/setup/addons").length;
  const commit = () => {
    addons[0].catalogs = addons[0].catalogs.map((c) => ({ ...c, enabled: saves.at(-1).picked.includes(c.key) }));
    saves.at(-1).ok();
  };

  // Asked for before the tick, answered after the save.
  hold = true;
  api.loadAddons();
  tick("movie:c0", true);
  commit();
  await settle();
  hold = false;
  const before = listings();
  reads.shift()();
  await settle();
  assert.deepEqual(on(), ["movie:c0"]);
  assert.equal(listings(), before + 1, "a current list is read instead");

  // Asked for and answered while the save is on its way.
  tick("movie:c1", true);
  api.loadAddons();
  await settle();
  assert.equal(on().length, 2);
  commit();
  await settle();
  assert.equal(on().length, 2);
});

test("a long catalog list folds, opens in place and stays open while it is edited", async () => {
  const { section, cards, saves, tick } = await catalogCards([
    { id: "big", name: "Big", status: "ok", catalogs: catalogsNamed(12, [1, 4, 7]) },
    { id: "all", name: "All on", status: "ok", catalogs: catalogsNamed(12, [...Array(12).keys()]) },
    { id: "none", name: "None on", status: "ok", catalogs: catalogsNamed(7) },
    { id: "small", name: "Small", status: "ok", catalogs: catalogsNamed(6) },
  ]);
  const shown = (card) => plain(byClass(card, "profile-library-item").filter((row) => !row.hidden).map((row) => row.children[1].textContent));
  const headings = (card) => plain(byClass(card, "addon-catalogs-group").filter((g) => !g.hidden).map((g) => g.children[0].textContent));
  const toggle = (card) => findAll(card, (node) => node.dataset?.action === "catalogs-toggle")[0];
  const [big, all, none, small] = cards;
  assert.deepEqual(shown(big), ["Catalog 1", "Catalog 4", "Catalog 7"], "the ones that are on");
  assert.deepEqual(headings(big), ["Series"], "no heading without rows");
  assert.equal(shown(all).length, 6);
  assert.equal(shown(none).length, 3);
  assert.equal(shown(small).length, 6);
  assert.equal(toggle(small), undefined);
  assert.equal(toggle(big).textContent, "Show all 12 catalogs");
  assert.equal(toggle(big).getAttribute("aria-expanded"), "false");

  // Folded, a catalog that is switched off stays where it is until the list is folded again.
  tick("movie:c1", false);
  assert.equal(shown(big).length, 3);
  saves.at(-1).ok();
  await settle();
  assert.equal(shown(big).length, 3);

  const button = toggle(big);
  button.focus();
  button.dispatch("click");
  assert.equal(shown(big).length, 12);
  assert.deepEqual(headings(big), ["Movies", "Series", "Anime"]);
  assert.equal(toggle(big).textContent, "Show fewer");
  assert.equal(toggle(big).getAttribute("aria-expanded"), "true");
  tick("movie:c0", true);
  assert.equal(shown(big).length, 12, "open while saving");
  saves.at(-1).ok();
  await settle();
  assert.equal(shown(big).length, 12, "and after");
  toggle(big).dispatch("click");
  assert.deepEqual(shown(big), ["Catalog 0", "Catalog 4", "Catalog 7"]);
  // Verify and Remove come right after the list.
  assert.deepEqual(plain(findAll(big, (n) => ["verify", "remove"].includes(n.dataset?.action)).map((n) => textOf(n).trim())), ["Verify", "Remove"]);
  assert.equal(byClass(section, "addon-catalog-name")[0].title, "Catalog 0");
});

test("checking an addon that lost its catalogs clears its picks", async () => {
  let reply = { valid: true, status: "ok" };
  const { section, on } = await catalogCards([{ id: "lists", name: "Lists", status: "ok", catalogs: catalogsNamed(3, [0]) }], {
    "POST /api/v1/setup/addons/validate": () => jsonReply(200, { id: "lists", ...reply }),
  });
  const verify = async () => {
    findAll(section, (node) => node.dataset?.action === "verify")[0].dispatch("click");
    await settle();
  };
  await verify();
  assert.deepEqual(on(), ["movie:c0"], "a brain that says nothing about catalogs changes nothing");
  reply = { valid: false, status: "unreachable", catalogs: [] };
  await verify();
  assert.deepEqual(on(), ["movie:c0"], "nor does a failed check");
  reply = { valid: true, status: "ok", catalogs: [] };
  await verify();
  assert.equal(byClass(section, "addon-catalogs").length, 0);
});

test("a save that lands after a check does not bring back catalogs the addon dropped", async () => {
  let catalogs = [];
  const { section, saves, tick, box, on, calls } = await catalogCards([{ id: "lists", name: "Lists", status: "ok", catalogs: catalogsNamed(3, [0]) }], {
    "POST /api/v1/setup/addons/validate": () => jsonReply(200, { id: "lists", valid: true, status: "ok", catalogs }),
  });
  const verify = async () => {
    findAll(section, (node) => node.dataset?.action === "verify")[0].dispatch("click");
    await settle();
  };

  // One catalog is left: the late answer still counts as the pick, but not as the list.
  tick("movie:c1", true);
  tick("movie:c2", true);
  catalogs = catalogsNamed(2, [0]);
  await verify();
  assert.equal(box("movie:c2"), undefined);
  saves[0].ok();
  await settle();
  assert.equal(box("movie:c2"), undefined);
  assert.deepEqual(on().sort(), ["movie:c0", "movie:c1"]);
  assert.equal(saves.length, 1, "a tick on a catalog that is gone is not sent");

  // None are left, whether the save works out or not.
  for (const finish of ["ok", "fail"]) {
    catalogs = catalogsNamed(2, [0, 1]);
    await verify();
    tick("movie:c1", false);
    catalogs = [];
    await verify();
    assert.equal(byClass(section, "addon-catalogs").length, 0);
    saves.at(-1)[finish]();
    await settle();
    assert.equal(byClass(section, "addon-catalogs").length, 0, finish);
  }
  assert.equal(calls.filter((c) => c.method === "POST" && c.url === "/api/v1/setup/addons").length, 3);
});

test("switching off the open shelf brings the shelf that takes over into view", async () => {
  const shelf = (id, label) => ({ id, label, section: "movies", group: "list" });
  const GEMS = shelf("hidden_gems", "Hidden Gems");
  const TOP = shelf("addoncat:lists:movie:top", "Lists: The Top Two Hundred and Fifty Movies of All Time");
  const LAST = shelf("addoncat:lists:movie:last", "Last");
  let categories = [GEMS, TOP, LAST];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      if (url === "/api/v1/discovery") return jsonReply(200, { categories });
      return jsonReply(200, { items: [], rails: [], has_more: false, categories: [] });
    },
  });
  const { api } = remote;
  const row = remote.elementById("shelf-chips");
  // 200px wide, every chip 100px, laid out from the current scroll position.
  let scroll = 0;
  Object.defineProperty(row, "scrollLeft", { get: () => scroll, set: (x) => { scroll = x; } });
  row.getBoundingClientRect = () => ({ left: 0, width: 200 });
  const place = row.replaceChildren;
  row.replaceChildren = (...chips) => {
    place(...chips);
    chips.forEach((chip, i) => { chip.getBoundingClientRect = () => ({ left: i * 100 - scroll, width: 100 }); });
  };
  remote.elementById("mode-browse").dispatch("click");
  await settle();
  remote.elementById("shelf-groups").children.find((c) => c.textContent === "Lists").dispatch("click");
  const checked = () => row.children.find((c) => c.getAttribute("aria-checked") === "true");
  assert.equal(checked().textContent, "Hidden Gems");
  assert.equal(scroll, -50, "centered (a browser clamps this to 0)");

  const top = row.children[1];
  assert.equal(top.title, TOP.label);
  assert.equal(top.getAttribute("aria-label"), TOP.label);
  row.children[2].dispatch("click");
  await settle();
  scroll = 170; // where the viewer left the row

  // A shelf left of the open one goes away and comes back: the open one stays put on screen.
  const left = () => checked().getBoundingClientRect().left;
  assert.equal(left(), 30);
  categories = [GEMS, LAST];
  api.invalidateBrowseShelves();
  await settle();
  assert.equal(checked().textContent, "Last");
  assert.equal(left(), 30);
  assert.equal(scroll, 70);
  categories = [GEMS, TOP, LAST];
  api.invalidateBrowseShelves();
  await settle();
  assert.equal(left(), 30);
  assert.equal(scroll, 170);

  // One right of it does not move the row at all.
  row.children[0].dispatch("click");
  await settle();
  scroll = 10;
  categories = [GEMS, LAST];
  api.invalidateBrowseShelves();
  await settle();
  assert.equal(checked().textContent, "Hidden Gems");
  assert.equal(scroll, 10);
  row.children[1].dispatch("click");
  await settle();

  // The open one goes away: whatever is open now is under the needle.
  categories = [GEMS, TOP];
  api.invalidateBrowseShelves();
  await settle();
  assert.equal(checked().textContent, "Hidden Gems");
  assert.equal(scroll, -50);
});

test("IMDb-only titles from an addon open, list their episodes and go on under the TMDb id", async () => {
  const calls = [];
  const episode = (season, number, title) => ({ season, episode: number, title });
  const seasons = [{ season_number: 1, episode_count: 2 }, { season_number: 2, episode_count: 1 }];
  const answers = {
    "/api/v1/series/tt0944947?inline_specials=1": {
      item: { id: "series:1399", kind: "series", title: "Thrones", ids: { tmdb: 1399, imdb: "tt0944947" } },
      seasons, active_season: 1, episodes: [episode(1, 1, "Winter"), episode(1, 2, "Kingsroad")],
      next_up: { season: 1, episode: 1 },
    },
    "/api/v1/series/1399/season/2?inline_specials=1": { episodes: [episode(2, 1, "North")] },
    // No TMDb: the brain keeps the IMDb id.
    "/api/v1/series/tt0000001?inline_specials=1": {
      item: { id: "series:tt0000001", kind: "series", title: "Rare", ids: { tmdb: null, imdb: "tt0000001" } },
      seasons, active_season: 1, episodes: [episode(1, 1, "One")],
    },
    "/api/v1/series/tt0000001/season/2?inline_specials=1": { episodes: [episode(2, 1, "Two")] },
    "/api/v1/media/movie%3Att0133093": { id: "movie:603", kind: "movie", title: "Matrix", ids: { tmdb: 603, imdb: "tt0133093" } },
  };
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      calls.push(String(url));
      if (url === "/api/v1/series/tt0000002?inline_specials=1") return jsonReply(404, { code: "NO_EPISODE_LIST", error: "no episode list for this show" });
      return Object.hasOwn(answers, url) ? jsonReply(200, answers[url]) : jsonReply(404, {});
    },
  });
  const { api } = remote;
  const node = (id) => remote.elementById(id);
  const open = async (id, kind, title) => {
    api.openTitle(api.titleFromItem({ id, kind, title }));
    await settle(20);
  };
  const listed = () => textOf(node("episode-list"));
  const pickSeason = async (index) => {
    node("season-pills").children[index].dispatch("click");
    await settle(20);
  };

  await open("series:tt0944947", "series", "Thrones");
  assert.equal(node("title-episodes").hidden, false);
  assert.match(listed(), /Winter.*Kingsroad/s);
  await pickSeason(1);
  assert.match(listed(), /North/);
  assert.ok(calls.includes("/api/v1/series/1399/season/2?inline_specials=1"), "the brain's id from here on");

  await open("series:tt0000001", "series", "Rare");
  assert.match(listed(), /One/);
  await pickSeason(1);
  assert.match(listed(), /Two/);

  // An anime card without a franchise spine lists the show's seasons.
  await open("anime:tt0944947", "anime", "Thrones");
  assert.ok(calls.includes("/api/v1/works/by-media/anime%3Att0944947?inline_specials=1&split_specials=1"));
  assert.match(listed(), /Winter/);

  // Nothing lists this one: say what would help, and offer to try again.
  await open("series:tt0000002", "series", "Nobody");
  assert.equal(node("title-episodes").hidden, false);
  assert.match(node("episodes-status").textContent, /TMDb key/);
  assert.equal(node("episodes-retry").hidden, false);

  await open("movie:tt0133093", "movie", "Matrix");
  assert.equal(api.mergeTitle({ mediaId: "movie:tt0133093" }, { id: "movie:603", kind: "movie" }).mediaId, "movie:603");
  assert.equal(api.mergeTitle({ mediaId: "anime:5" }, { id: "series:5", kind: "series" }).mediaId, "anime:5");
  assert.equal(node("title-trailer").hidden, false, "it has a TMDb id now");
});

test("a local-only show lists its year seasons by its own id, anime and watched ones too", async () => {
  const calls = [];
  const id = "lshow_0123456789abcdef";
  const detail = (kind) => ({
    item: { id: `${kind}:${id}`, kind, title: "Looney Tunes", ids: {} },
    seasons: [{ season_number: 1930, name: "1930", episode_count: 1 }, { season_number: 1932, name: "1932", episode_count: 1 }],
    active_season: 1930, episodes: [{ season: 1930, episode: 1, title: "Sinkin’ in the Bathtub" }],
  });
  const answers = {
    [`/api/v1/series/${id}?inline_specials=1`]: detail("anime"),
    [`/api/v1/series/${id}/season/1932?inline_specials=1`]: { episodes: [{ season: 1932, episode: 1, title: "Ride Him, Bosko!" }] },
  };
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      calls.push(String(url));
      return Object.hasOwn(answers, url) ? jsonReply(200, answers[url]) : jsonReply(404, {});
    },
  });
  const { api } = remote;
  const node = (name) => remote.elementById(name);
  const listed = () => textOf(node("episode-list"));
  for (const item of [{ id: `anime:${id}`, kind: "anime" }, { id: `series:${id}`, kind: "series", work_id: 41 }]) {
    calls.length = 0;
    api.openTitle(api.titleFromItem({ ...item, title: "Looney Tunes" }));
    await settle(20);
    assert.match(listed(), /Bathtub/);
    assert.match(textOf(node("season-pills")), /1930.*1932/s);
    node("season-pills").children[1].dispatch("click");
    await settle(20);
    assert.match(listed(), /Bosko/);
    assert.ok(calls.includes(`/api/v1/series/${id}?inline_specials=1`));
    assert.equal(calls.some((url) => url.startsWith("/api/v1/works/by-media") || url === "/api/v1/works/41"), false);
  }
});

test("a just-added or just-verified addon shows its catalogs without reloading the addon list", async () => {
  let listings = 0;
  const { api, remote, calls } = sourcesRemote({
    "GET /api/v1/setup/status": () => jsonReply(200, SETUP_READY),
    // Only the first listing ever answers: the rest has to come from the replies themselves.
    "GET /api/v1/setup/addons": () => (listings++
      ? new Promise(() => {})
      : jsonReply(200, { addons: [{ id: "aio", name: "AIOStreams", status: "unchecked" }] })),
    "POST /api/v1/setup/addons": () => jsonReply(200, { id: "lists", addon: ADDON_LISTS, persisted: true, validated: true }),
    "POST /api/v1/setup/addons/validate": () => jsonReply(200, {
      id: "aio", valid: true, status: "ok", catalogs: [{ key: "movie:new", name: "New", section: "movies", enabled: false }],
    }),
  });
  api.openSetupSheet("setup");
  await settle();
  const section = findAll(remote.elementById("setup-groups"), (node) => node.id === "addon-section")[0];
  section.isConnected = true;
  const boxes = () => findAll(section, (node) => node.type === "checkbox" && node.dataset.action?.startsWith("catalog:")).map((b) => b.dataset.action);
  assert.deepEqual(plain(boxes()), []);
  findAll(section, (node) => node.dataset?.action === "verify")[0].dispatch("click");
  await settle();
  assert.deepEqual(plain(boxes()), ["catalog:movie:new"]);

  findAll(section, (node) => node.textContent === "Add addon")[0].dispatch("click");
  findAll(section, (node) => node.id === "addon-url")[0].value = "https://lists.example.com/manifest.json";
  byClass(section, "secret-form")[0].dispatch("submit", { preventDefault() {} });
  await settle();
  assert.deepEqual(plain(boxes()), ["catalog:movie:new", "catalog:movie:top", "catalog:series:mdblist:12", "catalog:anime:cours"]);
  assert.equal(calls.filter((c) => c.method === "POST").length, 2);
});

test("Browse keeps addon shelves beside the native anime catalog and picks up shelves that warm late", async () => {
  const shelf = (id, label, section) => ({ id, label, section, group: "list" });
  const TOP = shelf("addoncat:lists:movie:top", "Top Movies", "movies");
  const COURS = shelf("addoncat:lists:anime:cours", "Cours", "anime");
  const legacy = shelf("popular_anime", "Legacy Anime", "anime");
  const films = shelf("lens:films", "Films", "anime");
  const gems = shelf("hidden_gems", "Hidden Gems", "movies");
  let main = { categories: [gems, legacy], addon_catalogs_warming: true };
  let anime = { categories: [films] };
  const calls = [];
  const retries = [];
  const remote = loadRemoteHelpers({
    dom: true,
    globals: {
      setTimeout(run, ms) {
        if (ms === 2500) return void retries.push(run);
        return setTimeout(run, ms);
      },
    },
    fetchImpl: async (url, init = {}) => {
      const p = String(url);
      calls.push(p);
      if (p === "/api/v1/discovery") return main ? jsonReply(200, main) : jsonReply(503, {});
      if (p === "/api/v1/anime/discovery") return jsonReply(200, anime);
      if (p === "/api/v1/setup/status") return jsonReply(200, SETUP_READY);
      if (p === "/api/v1/setup/addons") {
        return init.method === "POST" ? jsonReply(200, { id: "lists", addon: ADDON_LISTS }) : jsonReply(200, { addons: [ADDON_LISTS] });
      }
      return jsonReply(200, { items: [], rails: [], has_more: false });
    },
  });
  const { api } = remote;
  const count = (path) => calls.filter((p) => p.startsWith(path)).length;
  const lists = () => {
    const group = remote.elementById("shelf-groups").children.find((c) => c.textContent === "Lists");
    if (!group) return null;
    if (group.getAttribute("aria-checked") !== "true") group.dispatch("click");
    return plain(remote.elementById("shelf-chips").children.map((c) => c.textContent));
  };

  remote.elementById("mode-browse").dispatch("click");
  await settle();
  assert.deepEqual(lists(), ["Hidden Gems"]);
  await settle();
  const feeds = count("/api/v1/feed/");
  assert.equal(retries.length, 1, "a warming brain is asked again");

  // The manifest is in: the shelf joins the row, and the open grid is left alone.
  main = { categories: [gems, legacy, TOP, COURS] };
  retries.shift()();
  await settle();
  assert.deepEqual(plain(remote.elementById("shelf-chips").children.map((c) => c.textContent)), ["Hidden Gems", "Top Movies"]);
  assert.equal(count("/api/v1/feed/"), feeds);
  assert.equal(count("/api/v1/home"), 1);
  assert.equal(retries.length, 0, "nothing left to wait for");

  // A native anime catalog replaces the legacy shelves, but never an addon's.
  api.selectSection("anime");
  assert.deepEqual(lists(), ["Films", "Cours"]);
  anime = { categories: [films, COURS] };
  api.openSetupSheet("setup");
  await settle();
  const section = findAll(remote.elementById("setup-groups"), (node) => node.id === "addon-section")[0];
  const box = findAll(section, (node) => node.dataset?.action === "catalog:movie:top")[0];
  const before = count("/api/v1/discovery");
  main = { categories: [gems, legacy, COURS] };
  box.checked = false;
  box.dispatch("change");
  await settle();
  assert.equal(count("/api/v1/discovery"), before + 1, "saving a pick refreshes Browse");
  assert.deepEqual(lists(), ["Films", "Cours"], "listed once");
  api.selectSection("movies");
  assert.deepEqual(lists(), ["Hidden Gems"]);

  // An empty anime catalog means "keep the legacy ones".
  anime = { categories: [] };
  api.invalidateBrowseShelves();
  await settle();
  api.selectSection("anime");
  assert.deepEqual(lists(), ["Legacy Anime", "Cours"]);

  // A brain that is briefly away does not blank what is on screen; the next visit asks again.
  main = null;
  api.invalidateBrowseShelves();
  await settle();
  assert.deepEqual(lists(), ["Legacy Anime", "Cours"]);
  assert.equal(api.browseView().loaded, false);

  // While on the remote nothing is fetched until Browse opens.
  main = { categories: [gems, legacy, TOP], addon_catalogs_warming: true };
  remote.elementById("mode-remote").dispatch("click");
  const idle = count("/api/v1/discovery");
  api.invalidateBrowseShelves();
  await settle();
  assert.equal(count("/api/v1/discovery"), idle);
  remote.elementById("mode-browse").dispatch("click");
  await settle();
  assert.equal(count("/api/v1/discovery"), idle + 1);
  for (let i = 0; i < 5 && retries.length; i++) {
    retries.shift()();
    await settle();
  }
  assert.equal(count("/api/v1/discovery"), idle + 4, "retries are bounded");

  // Every later visit checks again. Nothing new, or no answer: the open grid stays.
  const revisit = async () => {
    remote.elementById("mode-remote").dispatch("click");
    remote.elementById("mode-browse").dispatch("click");
    await settle();
  };
  main = { categories: [gems, legacy, TOP] };
  await revisit();
  api.selectSection("movies");
  assert.deepEqual(lists(), ["Hidden Gems", "Top Movies"]);
  await settle();
  const shown = count("/api/v1/feed/");
  main = null;
  await revisit();
  main = { categories: [gems, legacy, TOP] };
  await revisit();
  assert.equal(count("/api/v1/feed/"), shown, "an unchanged list does not reload the open shelf");
  assert.deepEqual(lists(), ["Hidden Gems", "Top Movies"]);

  // An addon that was set up on another screen shows up without reloading the page.
  const NEW = shelf("addoncat:other:movie:new", "New", "movies");
  main = { categories: [gems, legacy, TOP, NEW] };
  await revisit();
  assert.deepEqual(lists(), ["Hidden Gems", "Top Movies", "New"]);
  assert.equal(count("/api/v1/feed/"), shown);
});

test("a Browse check whose anime catalog fails keeps the native anime shelves and the open grid", async () => {
  const shelf = (id, label, section = "anime") => ({ id, label, section, group: "list" });
  const FILMS = shelf("lens:films", "Films");
  const COURS = shelf("addoncat:lists:anime:cours", "Cours");
  const NEW = shelf("addoncat:lists:anime:new", "New");
  const legacy = shelf("popular_anime", "Legacy Anime");
  const gems = shelf("hidden_gems", "Hidden Gems", "movies");
  let main = { categories: [gems, legacy, COURS] };
  let anime = { categories: [FILMS, COURS] };
  const calls = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const p = String(url);
      calls.push(p);
      if (p === "/api/v1/discovery") return jsonReply(200, main);
      if (p === "/api/v1/anime/discovery") return anime ? jsonReply(200, anime) : jsonReply(503, {});
      return jsonReply(200, { items: [], rails: [], has_more: false });
    },
  });
  const { api } = remote;
  const feeds = () => calls.filter((p) => p.startsWith("/api/v1/feed/")).length;
  const chips = () => plain(remote.elementById("shelf-chips").children.map((c) => c.textContent));
  const revisit = async () => {
    remote.elementById("mode-remote").dispatch("click");
    remote.elementById("mode-browse").dispatch("click");
    await settle();
  };
  remote.elementById("mode-browse").dispatch("click");
  await settle();
  api.selectSection("anime");
  remote.elementById("shelf-groups").children.find((c) => c.textContent === "Lists").dispatch("click");
  await settle();
  assert.deepEqual(chips(), ["Films", "Cours"]);
  const open = feeds();

  anime = null;
  await revisit();
  assert.deepEqual(plain(api.browseView().shelves), ["hidden_gems", "lens:films", "addoncat:lists:anime:cours"]);
  assert.deepEqual(chips(), ["Films", "Cours"]);

  // The addon's own shelves still follow the main catalog.
  main = { categories: [gems, legacy, COURS, NEW] };
  await revisit();
  assert.deepEqual(chips(), ["Films", "Cours", "New"]);
  main = { categories: [gems, legacy] };
  await revisit();
  assert.deepEqual(chips(), ["Films"]);
  assert.equal(feeds(), open, "the open grid was left alone");

  // Only an answer replaces them.
  anime = { categories: [] };
  await revisit();
  assert.deepEqual(chips(), ["Legacy Anime"]);
});

test("a Browse check that answers late never undoes a newer list", async () => {
  const shelf = (id) => ({ id, label: id, group: "list", section: "movies" });
  let hold = null;
  let main = { categories: [shelf("trending_movies"), shelf("addoncat:lists:movie:old")] };
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const p = String(url);
      if (p === "/api/v1/discovery") {
        const reply = jsonReply(200, main);
        await hold;
        return reply;
      }
      if (p === "/api/v1/anime/discovery") return jsonReply(200, { categories: [] });
      return jsonReply(200, { items: [], rails: [], has_more: false });
    },
  });
  const shelves = () => plain(remote.api.browseView().shelves);
  remote.elementById("mode-browse").dispatch("click");
  await settle();
  // The visit reads the old list, then the addon's shelves change.
  let release;
  hold = new Promise((resolve) => { release = resolve; });
  main = { categories: [shelf("trending_movies"), shelf("addoncat:lists:movie:stale")] };
  remote.elementById("mode-remote").dispatch("click");
  remote.elementById("mode-browse").dispatch("click");
  await settle();
  hold = null;
  main = { categories: [shelf("trending_movies"), shelf("addoncat:lists:movie:new")] };
  remote.api.invalidateBrowseShelves();
  await settle();
  assert.deepEqual(shelves(), ["trending_movies", "addoncat:lists:movie:new"]);
  release();
  await settle();
  assert.deepEqual(shelves(), ["trending_movies", "addoncat:lists:movie:new"]);
});

test("AIOManager import previews, scrubs API key, warns on overlap, imports selected, and handles 410 expiry", async () => {
  let addons = [];
  let expireImport = false;
  let rejectKey = false;
  const { api, remote, calls } = sourcesRemote({
    "GET /api/v1/setup/status": () => jsonReply(200, {
      needs_setup: addons.length === 0,
      setup_token_required: false,
      setup_unlocked: true,
      playback_addon_configured: addons.some((a) => a.playback_links),
      scraper_plugin_installed: true,
      slots: [{ slot: "tmdb", label: "TMDb", role: "catalog", auth_mode: "api_key", configured: true }],
    }),
    "GET /api/v1/setup/addons": () => jsonReply(200, {
      builtin_scrapers: true,
      max_addons: 16,
      addons,
    }),
    "POST /api/v1/setup/addons/aiomanager/preview": () => {
      if (rejectKey) {
        return jsonReply(422, { code: "AIOMANAGER_KEY_REJECTED", error: "AIOManager rejected the API key" });
      }
      return jsonReply(200, {
        import_id: "b".repeat(64),
        expires_in_secs: 600,
        source_origin: "https://aio.example.com",
        total_remote: 3,
        truncated: false,
        configured_addons: 0,
        max_addons: 16,
        remaining_slots: 16,
        items: [
          {
            key: 0,
            name: "Cinemeta",
            origin: "https://v3-cinemeta.strem.io",
            has_streams: false,
            has_subtitles: false,
            enabled: true,
            importable: false,
            default_selected: false,
            skip_reason: "unsupported_resources",
          },
          {
            key: 1,
            name: "AIOStreams",
            suggested_id: "aiostreams",
            origin: "https://streams.example.com",
            has_streams: true,
            has_subtitles: false,
            enabled: true,
            importable: true,
            default_selected: true,
            overlaps_plugin: "torrentio",
          },
          {
            key: 3,
            name: "MDBList",
            origin: "https://mdblist.example.com",
            has_streams: false,
            has_subtitles: false,
            has_catalogs: true,
            enabled: true,
            importable: true,
            default_selected: false,
          },
          {
            key: 2,
            name: "LAN Comet",
            origin: "http://192.168.1.50:8000",
            has_streams: true,
            has_subtitles: false,
            enabled: true,
            importable: false,
            default_selected: false,
            skip_reason: "private_network_required",
          },
        ],
      });
    },
    "POST /api/v1/setup/addons/aiomanager/import": (body) => {
      if (expireImport) {
        return jsonReply(410, { code: "ADDON_IMPORT_EXPIRED", error: "this AIOManager preview has expired" });
      }
      const imported = {
        id: "aiostreams",
        name: "AIOStreams",
        origin: "https://streams.example.com",
        status: "ok",
        playback_links: true,
      };
      addons = [imported];
      return jsonReply(200, {
        imported_count: body.keys.length,
        skipped_count: 0,
        failed_count: 0,
        persisted: true,
        results: [{ key: 1, name: "AIOStreams", outcome: "imported", addon: imported }],
        addons,
      });
    },
  }, { token: "a".repeat(64) });

  api.openSetupSheet("setup");
  await settle();
  const section = findAll(remote.elementById("setup-groups"), (node) => node.id === "addon-section")[0];
  findAll(section, (node) => node.dataset?.action === "import-aiomanager")[0].dispatch("click");

  const urlInput = findAll(section, (node) => node.id === "aiomanager-url")[0];
  const keyInput = findAll(section, (node) => node.id === "aiomanager-key")[0];
  assert.equal(keyInput.type, "password");

  // 1. Upstream 422 rejected API key clears key input without relocking Brain setup.
  const collectText = (root) => findAll(root, () => true).map((n) => n.textContent || "").join(" ");
  rejectKey = true;
  urlInput.value = "https://aio.example.com";
  keyInput.value = "WRONG_KEY_1234";
  byClass(section, "aio-import-panel")[0].children[0].dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(keyInput.value, "", "rejected key must be scrubbed");
  assert.equal(api.setupView.unlocked, true, "upstream 422 must not lock Brain setup");
  assert.match(collectText(section), /AIOManager rejected the API key/);

  // 2. Valid preview scrubs both inputs, renders overlap warning + skipped breakdown.
  rejectKey = false;
  urlInput.value = "https://aio.example.com";
  keyInput.value = "SECRET_HYDRA_KEY_999";
  byClass(section, "aio-import-panel")[0].children[0].dispatch("submit", { preventDefault() {} });
  await settle();
  assert.equal(urlInput.value, "", "URL scrubbed after preview");
  assert.equal(keyInput.value, "", "API key scrubbed after preview");
  const previewText = collectText(section);
  assert.match(previewText, /AIOStreams/);
  assert.match(previewText, /Velvet’s scraper plugins are also enabled/);
  assert.match(previewText, /Skipped \(2\)/);
  const [streams, shelves] = byClass(section, "aio-import-row");
  assert.doesNotMatch(collectText(streams), /shelves/);
  assert.match(collectText(shelves), /MDBList.*Adds shelves to Browse only\. Unselected by default\./);
  assert.match(previewText, /--allow-private-network/);

  // 3. 410 expired preview returns to form without hiding Stream Sources.
  expireImport = true;
  findAll(section, (node) => /Import selected/.test(node.textContent || ""))[0].dispatch("click");
  await settle();
  assert.equal(section.hidden, false, "410 expired preview must never hide Stream Sources");
  assert.match(collectText(section), /preview has expired/);

  // 4. Re-fetch and import succeeds and adds the new card.
  expireImport = false;
  urlInput.value = "https://aio.example.com";
  keyInput.value = "SECRET_HYDRA_KEY_999";
  byClass(section, "aio-import-panel")[0].children[0].dispatch("submit", { preventDefault() {} });
  await settle();
  findAll(section, (node) => /Import selected/.test(node.textContent || ""))[0].dispatch("click");
  await settle();
  const importCall = calls.findLast((c) => c.url === "/api/v1/setup/addons/aiomanager/import");
  assert.deepEqual(importCall.body.keys, [1]);
  assert.match(collectText(section), /1 addon imported/);
  assert.equal(addons.length, 1);
});

test("Library-only browse auto-lands on Library, preserves A-Z sort across tabs, and hides duplicate library chips in Lists", async () => {
  const calls = [];
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url) => {
      const p = String(url);
      calls.push(p);
      if (p.endsWith("/api/v1/discovery")) {
        return jsonReply(200, {
          categories: [
            { id: "library:movies", label: "My Library", group: "list", section: "movies" },
            { id: "library:tv", label: "My Library", group: "list", section: "tv" },
            { id: "trending_movies", label: "Trending Now", group: "list", section: "movies" },
            { id: "hidden_gems", label: "Hidden Gems", group: "list", section: "movies" },
          ],
          library: { enabled: true, library_only: true, sections: ["movies", "tv"] },
        });
      }
      if (p.endsWith("/api/v1/anime/discovery")) return jsonReply(200, { categories: [] });
      if (p.endsWith("/api/v1/home")) return jsonReply(200, { rails: [] });
      if (p.includes("/api/v1/feed/library%3Aall%3Aaz") || p.includes("/api/v1/feed/library:all:az")) {
        return jsonReply(200, {
          feed: "library:all:az",
          title: "My Library",
          section: "library",
          page: 1,
          has_more: false,
          items: [{ id: "movie:438631", kind: "movie", title: "Dune", year: 2021, watched: true }],
        });
      }
      if (p.includes("/api/v1/feed/library%3Amovies%3Aaz") || p.includes("/api/v1/feed/library:movies:az")) {
        return jsonReply(200, {
          feed: "library:movies:az",
          title: "My Movies",
          section: "movies",
          page: 1,
          has_more: false,
          items: [{ id: "movie:438631", kind: "movie", title: "Dune", year: 2021, watched: true }],
        });
      }
      if (p.includes("/api/v1/feed/library%3Aall") || p.includes("/api/v1/feed/library:all")) {
        return jsonReply(200, {
          feed: "library:all",
          title: "My Library",
          section: "library",
          page: 1,
          has_more: false,
          items: [{ id: "movie:438631", kind: "movie", title: "Dune", year: 2021, watched: true }],
        });
      }
      return jsonReply(200, { items: [], has_more: false });
    },
  });

  // Wire the browse section radios in the stub DOM (matching index.html).
  const seg = remote.elementById("browse-sections");
  const makeRadio = (section, id) => {
    const btn = id ? remote.elementById(id) : remote.sandbox.document.createElement("button");
    btn.dataset.section = section;
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", section === "movies" ? "true" : "false");
    btn.tabIndex = section === "movies" ? 0 : -1;
    btn.hidden = section === "wrestling" || section === "library";
    btn.addEventListener("click", () => remote.api.selectSection(section, { user: true }));
    return btn;
  };
  seg.children = [
    makeRadio("movies"),
    makeRadio("tv"),
    makeRadio("anime"),
    makeRadio("wrestling", "browse-section-wrestling"),
    makeRadio("saved", "browse-section-saved"),
    makeRadio("library", "browse-section-library"),
  ];

  // Switch to Browse mode: library_only brain auto-lands on Library and loads library:all.
  remote.elementById("mode-browse").dispatch("click");
  await settle(25);
  const libBtn = remote.elementById("browse-section-library");
  assert.equal(libBtn.hidden, false);
  assert.equal(libBtn.getAttribute("aria-checked"), "true");
  assert.ok(calls.some((u) => u.includes("library%3Aall?") || u.includes("library:all?")), calls.join("\n"));

  // Hide watched never hides watched titles inside Library.
  remote.elementById("pref-hide-watched").dispatch("click");
  await settle(25);
  assert.equal(remote.elementById("browse-grid").children.length, 1);

  // Shelf groups prune empty Anime -> All, Movies, Series.
  const groupLabels = remote.elementById("shelf-groups").children.map((c) => c.textContent);
  assert.deepEqual(groupLabels, ["All", "Movies", "Series"]);

  // Flip sort to A-Z on All, then switch to Movies -> A-Z persists onto library:movies:az.
  const azChip = remote.elementById("shelf-chips").children.find((c) => c.textContent === "A–Z");
  assert.ok(azChip);
  azChip.dispatch("click");
  await settle(25);
  assert.ok(calls.some((u) => u.includes("library%3Aall%3Aaz") || u.includes("library:all:az")), calls.join("\n"));

  const moviesGroup = remote.elementById("shelf-groups").children.find((c) => c.textContent === "Movies");
  moviesGroup.dispatch("click");
  await settle(25);
  assert.ok(calls.some((u) => u.includes("library%3Amovies%3Aaz") || u.includes("library:movies:az")), calls.join("\n"));

  // Switching to Movies section hides duplicate `library:movies` from Lists while keeping ordinary lists.
  const moviesSectionBtn = [...remote.elementById("browse-sections").children].find((b) => b.dataset.section === "movies");
  moviesSectionBtn.dispatch("click");
  await settle(25);
  const listsGroup = remote.elementById("shelf-groups").children.find((c) => c.textContent === "Lists");
  assert.ok(listsGroup, "Lists group must exist for ordinary lists");
  listsGroup.dispatch("click");
  await settle(25);
  const listChipIds = remote.elementById("shelf-chips").children.map((c) => c.dataset.id);
  assert.ok(listChipIds.includes("hidden_gems"), "ordinary list chip must remain visible");
  assert.ok(!listChipIds.some((id) => (id || "").startsWith("library:")), "duplicate library:* chip must be hidden");
});

/** A Brain with a library whose sections can be narrowed by `facets[section]`, in Browse → Library. */
async function openLibrary({ facets, items = () => [{ id: "movie:1", kind: "movie", title: "Dune" }], page = null, respond = null }) {
  const feeds = [];
  const asked = [];
  const viewers = []; // the headers of each facets request
  const remote = loadRemoteHelpers({
    dom: true,
    fetchImpl: async (url, init = {}) => {
      const { pathname, searchParams } = new URL(String(url), "http://brain.test");
      const own = await respond?.(pathname, init);
      if (own) return jsonReply(200, own);
      if (pathname === "/api/v1/discovery") {
        return jsonReply(200, {
          categories: [{ id: "trending_movies", label: "Trending", group: "list", section: "movies" }],
          library: { enabled: true, library_only: true, sections: ["movies", "tv"] },
        });
      }
      if (pathname === "/api/v1/library/facets") {
        const section = searchParams.get("section");
        asked.push(section);
        viewers.push([init.headers["X-Velvet-Device"], init.headers["X-Velvet-Profile"]]);
        const found = await facets(section);
        return found ? jsonReply(200, { section, genres: [], tags: [], sources: [], ...found }) : jsonReply(500, { error: "x" });
      }
      if (pathname.startsWith("/api/v1/feed/library")) {
        const feed = decodeURIComponent(pathname.slice("/api/v1/feed/".length));
        const query = Object.fromEntries(searchParams);
        feeds.push({ feed, ...query });
        return jsonReply(200, page?.(query) || { page: Number(query.page), has_more: query.page === "1", items: items(query) });
      }
      return jsonReply(200, { items: [], categories: [], rails: [], has_more: false });
    },
  });
  const node = remote.elementById;
  node("mode-browse").dispatch("click");
  await settle(25);
  const pick = async (id, value) => {
    node(id).value = value;
    node(id).dispatch("change");
    await settle(25);
  };
  const tap = async (row, label) => {
    node(row).children.find((c) => c.textContent === label).dispatch("click");
    await settle(25);
  };
  return { remote, node, feeds, asked, viewers, pick, tap, labels: (id) => plain(node(id).children.map((o) => o.textContent)) };
}

test("Library filters narrow the shelf, outlive a sort flip, page along, and leave with the section", async () => {
  const sources = [{ id: "local:nas", label: "NAS" }, { id: "adapter:jf", label: "Jellyfin" }];
  const lib = await openLibrary({
    facets: (section) => (section === "tv"
      ? { genres: ["drama"], sources: sources.slice(0, 1) }
      : { genres: ["Drama", "Noir"], tags: ["all", "Date Night"], sources }),
  });
  const { node, feeds, asked, pick, tap, labels } = lib;
  const last = () => plain(feeds.at(-1));
  assert.equal(node("library-filters").hidden, false);
  assert.deepEqual(labels("library-watch"), ["All", "Unwatched", "In Progress"]);
  assert.deepEqual(labels("library-genre"), ["Genre", "Drama", "Noir"]);
  assert.deepEqual(labels("library-source"), ["Source", "NAS", "Jellyfin"]);
  assert.equal(node("library-clear").hidden, true);
  assert.deepEqual(last(), { feed: "library:all", page: "1" }, "nothing is asked for until something is picked");

  await tap("library-watch", "In Progress");
  assert.deepEqual(last(), { feed: "library:all", page: "1", watch: "in_progress" });
  assert.deepEqual(plain(node("library-watch").children.map((c) => c.getAttribute("aria-checked"))), ["false", "false", "true"]);
  await pick("library-genre", "Drama");
  await pick("library-tag", "all");
  await pick("library-source", "local:nas");
  const all = { watch: "in_progress", genre: "Drama", tag: "all", source: "local:nas" };
  assert.deepEqual(last(), { feed: "library:all", page: "1", ...all });
  assert.equal(node("library-clear").hidden, false);
  await tap("shelf-chips", "A–Z");
  assert.deepEqual(last(), { feed: "library:all:az", page: "1", ...all });
  node("browse-more").dispatch("click");
  await settle(25);
  assert.deepEqual(last(), { feed: "library:all:az", page: "2", ...all });
  assert.deepEqual(asked, ["all"], "sorting and paging ask for no new lists");

  // Series have no tags and one source: those lists go, with what was picked from them.
  await tap("shelf-groups", "Series");
  assert.deepEqual(asked, ["all", "tv"]);
  assert.deepEqual(last(), { feed: "library:tv:az", page: "1", watch: "in_progress", genre: "drama" });
  assert.deepEqual([node("library-genre").hidden, node("library-tag").hidden, node("library-source").hidden], [false, true, true]);

  node("library-clear").dispatch("click");
  await settle(25);
  assert.deepEqual(last(), { feed: "library:tv:az", page: "1" });
  assert.equal(node("library-clear").hidden, true);

  await tap("library-watch", "Unwatched");
  lib.remote.api.selectSection("movies", { user: true });
  await settle(25);
  assert.equal(node("library-filters").hidden, true);
  const before = feeds.length;
  lib.remote.api.selectSection("library", { user: true });
  await settle(25);
  assert.equal(node("library-filters").hidden, false);
  assert.equal(feeds.length, before + 1);
  assert.equal(last().watch, undefined, "filters are gone after leaving the Library");
});

test("a library without labels shows no empty lists, and a filter with no titles offers a way out", async () => {
  for (const facets of [() => ({ sources: [{ id: "local:nas", label: "NAS" }] }), () => null]) {
    const { node, feeds, tap } = await openLibrary({
      facets,
      items: (query) => (query.watch ? [] : [{ id: "movie:1", kind: "movie", title: "Dune" }]),
    });
    for (const id of ["library-picks", "library-genre", "library-tag", "library-source"]) assert.equal(node(id).hidden, true, id);
    assert.equal(node("browse-unfilter").hidden, true);
    await tap("library-watch", "Unwatched");
    assert.match(node("browse-status").textContent, /No titles match these filters/);
    assert.equal(node("browse-unfilter").hidden, false);
    node("browse-unfilter").dispatch("click");
    await settle(25);
    assert.deepEqual(plain(feeds.at(-1)), { feed: "library:all", page: "1" });
    assert.equal(node("browse-status").textContent, "");
    assert.equal(node("browse-unfilter").hidden, true);
    assert.equal(node("browse-grid").children.length, 1);
  }
});

test("another viewer never sees the last one's filters or the lists behind them", async () => {
  let viewer = "parent";
  const { remote, node, feeds, viewers, pick, labels } = await openLibrary({
    facets: () => (viewer === "parent" ? { tags: ["Secret"] } : null),
  });
  const room = (audience) => remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null, audience }] });
  await remote.api.connect();
  room({ kind: "everyone" });
  await settle(25);
  await pick("library-tag", "Secret");
  assert.equal(feeds.at(-1).tag, "Secret");
  assert.deepEqual(plain(viewers.at(-1)), [TV.device_id, EVERYONE.id]);
  viewer = "kid";
  room(ALEX_AUDIENCE);
  assert.equal(node("library-filters").hidden, true);
  assert.deepEqual(labels("library-tag"), ["Tag"], "gone before the next viewer's own shelf has loaded");
  await settle(25);
  assert.equal(node("library-filters").hidden, false);
  assert.equal(node("library-tag").hidden, true);
  assert.equal(feeds.at(-1).tag, undefined);
  assert.deepEqual(plain(viewers.at(-1)), [TV.device_id, ALEX.id], "the lists are asked for as the viewer who will read them");
});

test("another Library tab waits for its own lists, so a pick it has none of never empties the shelf", async () => {
  let answer = null;
  const { node, feeds, pick, tap } = await openLibrary({
    facets: (section) => (section === "tv"
      ? new Promise((resolve) => { answer = () => resolve({ genres: ["Drama"] }); })
      : { genres: ["Drama", "Noir"], tags: ["Date Night"] }),
  });
  await pick("library-tag", "Date Night");
  let before = feeds.length;
  await tap("shelf-groups", "Series");
  assert.equal(feeds.length, before, "nothing is asked for with a tag Series may not have");
  assert.equal(node("browse-grid").getAttribute("aria-busy"), "true");
  assert.equal(node("browse-more").hidden, true, "the last shelf can't be paged meanwhile");
  // Whatever else is chosen meanwhile waits for the same lists.
  await tap("shelf-chips", "A–Z");
  await pick("library-genre", "Drama");
  assert.equal(feeds.length, before);
  assert.equal(node("browse-unfilter").hidden, true);
  answer();
  await settle(25);
  assert.deepEqual(plain(feeds.slice(before)), [{ feed: "library:tv:az", page: "1", genre: "Drama" }]);
  assert.equal(node("browse-status").textContent, "");
  assert.equal(node("browse-grid").children.length, 1);

  // With nothing picked there is nothing to wait for.
  node("library-clear").dispatch("click");
  await settle(25);
  await tap("shelf-groups", "Movies");
  before = feeds.length;
  await tap("shelf-groups", "Series");
  assert.deepEqual(plain(feeds.slice(before)), [{ feed: "library:tv:az", page: "1" }]);
});

test("a source is carried to another tab by its exact id, a genre in whatever case it has there", async () => {
  const source = (id) => ({ id, label: id });
  const { feeds, pick, tap } = await openLibrary({
    facets: (section) => (section === "tv"
      ? { genres: ["DRAMA"], sources: [source("local:nas"), source("local:usb")] }
      : { genres: ["Drama"], sources: [source("local:NAS"), source("local:usb")] }),
  });
  await pick("library-genre", "Drama");
  await pick("library-source", "local:NAS");
  await tap("shelf-groups", "Series");
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:tv", page: "1", genre: "DRAMA" }, "local:nas is another library");
  await pick("library-source", "local:usb");
  await tap("shelf-groups", "Movies");
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:movies", page: "1", genre: "Drama", source: "local:usb" });
});

test("watching something reloads a Library narrowed by watch state from its first page", async () => {
  const film = (n) => ({ id: `movie:${n}`, kind: "movie", title: `Film ${n}` });
  let left = [1, 2, 3];
  const { remote, node, feeds, tap } = await openLibrary({
    facets: () => null,
    items: (query) => (query.page === "1" ? left.map(film) : [film(9)]),
    respond: (path, init) => (path === "/api/v1/watched" && init.method === "POST" ? { ok: true } : null),
  });
  await remote.api.connect();
  await settle(25);
  const shown = () => plain(node("browse-grid").children.map((li) => li.dataset.id));
  const changed = (extra) => remote.socket.receive({ type: "watched_changed", media_id: "movie:1", scope: "title", watched: true, ...extra });

  let before = feeds.length;
  changed();
  await settle(25);
  assert.equal(feeds.length, before, "an unfiltered shelf keeps its place");

  await tap("library-watch", "Unwatched");
  node("browse-more").dispatch("click");
  await settle(25);
  assert.deepEqual(shown(), ["movie:1", "movie:2", "movie:3", "movie:9"]);
  left = [2, 3];
  changed();
  await settle(25);
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:all", page: "1", watch: "unwatched" });
  assert.deepEqual(shown(), ["movie:2", "movie:3"]);

  before = feeds.length;
  changed({ viewer_id: ALEX.id });
  await settle(25);
  assert.equal(feeds.length, before, "another viewer's watching changes nothing here");

  // Marked on this phone: no need to wait for the brain's own event.
  remote.api.openTitle(remote.api.titleFromItem(film(2)));
  await settle(25);
  left = [3];
  before = feeds.length;
  node("title-watched").dispatch("click");
  await settle(25);
  assert.equal(feeds.length, before + 1);
  assert.deepEqual(shown(), ["movie:3"]);
});

test("removing a title from history reloads a watch-filtered Library even after its sheet is closed", async () => {
  const film = (n) => ({ id: `movie:${n}`, kind: "movie", title: `Film ${n}`, runtime_mins: 100, progress: { position_secs: 1800, duration_secs: 6000 } });
  let left = [1, 2];
  let removed = null;
  const { remote, node, feeds, tap } = await openLibrary({
    facets: () => null,
    items: () => left.map(film),
    respond: (path) => (path === "/api/v1/history/remove"
      ? new Promise((resolve) => { removed = () => resolve({ removal_id: "r1" }); })
      : null),
  });
  await tap("library-watch", "In Progress");
  remote.api.openTitle(remote.api.titleFromItem(film(1)));
  await settle(25);
  assert.equal(node("title-remove-history").hidden, false);
  const before = feeds.length;
  node("title-remove-history").dispatch("click");
  await settle(25);
  assert.ok(removed, "the removal is on its way");
  node("title-sheet").close();
  await new Promise((resolve) => setTimeout(resolve, 15)); // the sheet's close event comes from a timer
  assert.equal(feeds.length, before, "closing the sheet alone reloads nothing");
  left = [2];
  removed();
  await settle(25);
  assert.deepEqual(plain(feeds.slice(before)), [{ feed: "library:all", page: "1", watch: "in_progress" }]);
  assert.deepEqual(plain(node("browse-grid").children.map((li) => li.dataset.id)), ["movie:2"]);
});

/** Watch Here on an event playlist with one subtitle, whose windows and timing a test controls. */
async function timedSubtitle({ respond = () => 200, note = () => "from=0.000 until=300.000 complete=0", sync = () => ({ state: "timed", variant: "clock" }) } = {}) {
  const revision = (v, extra = {}) => ({
    lane: "remux",
    playlist: "event",
    subtitles: [{
      id: 0, sync_id: "lease", label: "English", lang: "en", origin: "embedded", role: "full", progressive: true,
      vtt_url: `/api/v1/watch/s1/subs/0.vtt?c=cap${v}&v=${v}`, playlist_url: "", ...extra,
    }],
    auto_subtitle: 0,
    offset_secs: v === 1 ? 0 : 100,
  });
  const info = revision(1);
  const routes = pickerRoutes({ session: { ...revision(1), start_secs: 0, duration_secs: 7200 }, info });
  const windows = [];
  const cues = [];
  const harness = await catchPicker(routes, {
    navigator: PIXEL,
    globals: { VTTCue: class { constructor(startTime, endTime, text) { Object.assign(this, { startTime, endTime, text }); } } },
  }, ({ remote }) => {
    const fetch = remote.sandbox.fetch;
    remote.sandbox.fetch = async (url, init) => {
      const at = new URL(url, "http://127.0.0.1:7420");
      if (at.pathname.endsWith("/subtitles/sync")) return jsonReply(200, sync(at.searchParams.get("id")));
      if (!at.pathname.endsWith("/subs/0.vtt")) return fetch(url, init);
      const q = at.searchParams;
      const timing = q.get("timing") || (q.get("original") ? "original" : "plain");
      windows.push(timing);
      const status = await respond(timing);
      const text = `WEBVTT\nNOTE velvet ${note(timing)}\n\n00:02:00.000 --> 00:02:02.000\n${timing}\n`;
      return { ok: status === 200, status, text: async () => text };
    };
    const video = remote.elementById("watch-video");
    const list = [];
    Object.defineProperty(video, "textTracks", { configurable: true, value: list });
    video.addTextTrack = () => {
      const track = { mode: "disabled", cues, addCue: (c) => cues.push(c), removeCue: (c) => cues.splice(cues.indexOf(c), 1) };
      list.push(track);
      return track;
    };
  });
  await settle();
  const { api } = harness.remote;
  const resumed = async (extra) => {
    const next = revision(2, extra);
    Object.assign(info, next);
    api.watchState.session.offset_secs = next.offset_secs;
    await api.refreshSessionInfo(api.watchState.session);
    await settle();
  };
  const row = async (match) => {
    harness.remote.elementById("watch-subs").dispatch("click");
    await settle();
    const found = harness.remote.elementById("watch-subs-list").children.find((r) => match.test(optionLabel(r)));
    found.dispatch("click", { stopPropagation() {} });
    await settle();
  };
  return { ...harness, api, windows, cues, resumed, row };
}

test("a resumed event playlist moves the captions with it, without loading them again", async () => {
  const { api, windows, cues, resumed } = await timedSubtitle();
  assert.equal(cues[0].text, "clock");
  assert.equal(cues[0].startTime, 120);
  const before = windows.length;
  // `/resume` answers with a new revision, a new token and a new zero.
  await resumed();
  assert.equal(cues[0].startTime, 20);
  assert.equal(cues[0].text, "clock");
  assert.equal(windows.length, before);
  assert.equal(api.watchState.subtitleClock.original, false);

  // Cues that do need replacing are moved first: the old zero is already gone.
  let release;
  const slow = await timedSubtitle({ respond: (timing) => (timing === "next" ? new Promise((r) => { release = r; }) : 200), sync: (id) => ({ state: "timed", variant: id === "lease" ? "clock" : "next" }) });
  await slow.resumed({ sync_id: "lease-2" });
  assert.equal(slow.cues[0].startTime, 20);
  release(200);
  await settle();
  assert.equal(slow.cues[0].text, "next");
});

test("a window still loading when the playlist restarts is asked for again under the new revision", async () => {
  let first = true;
  const stuck = await timedSubtitle({
    sync: () => ({ state: "unavailable" }),
    respond: () => (first ? ((first = false), new Promise(() => {})) : 200),
  });
  assert.deepEqual([stuck.windows.length, stuck.cues.length], [1, 0]);
  await stuck.resumed();
  assert.equal(stuck.windows.length, 2);
  assert.equal(stuck.cues[0].startTime, 20);
});

test("a timing change that fails to load is tried again and never half applied", async () => {
  let up = false;
  const { api, windows, cues } = await timedSubtitle({ respond: (timing) => (timing === "clock" && !up ? 502 : 200) });
  const state = api.watchState.subState;
  assert.equal(cues[0].text, "plain");
  assert.deepEqual(windows, ["plain", "clock"]);
  api.pokeSubtitles();
  await settle();
  assert.equal(windows.length, 2, "not hammered");
  state.retryAt = 0;
  api.pokeSubtitles();
  await settle();
  assert.deepEqual(windows, ["plain", "clock", "clock"]);
  assert.ok(state.retryAt > Date.now() + 3000, "waits longer each time");
  up = true;
  state.retryAt = 0;
  api.pokeSubtitles();
  await settle();
  assert.deepEqual(cues.map((c) => c.text), ["clock"]);
  api.pokeSubtitles();
  await settle();
  assert.equal(windows.length, 4);
});

test("a window that covers nothing where the viewer is never replaces the captions there", async () => {
  // Nothing read yet, then an answer for another part of the film, then the real one.
  const notes = ["from=0.000 until=0.000 complete=0", "from=600.000 until=900.000 complete=0", "from=0.000 until=300.000 complete=0"];
  let served = 0;
  const { api, windows, cues } = await timedSubtitle({
    note: (timing) => (timing === "clock" ? notes[served] : notes[2]),
  });
  const state = api.watchState.subState;
  for (; served < 2; served += 1) {
    if (served) {
      state.retryAt = 0;
      api.pokeSubtitles();
      await settle();
    }
    assert.deepEqual(cues.map((c) => c.text), ["plain"]);
    assert.notEqual(state.url, state.wanted, "still to be replaced");
    assert.ok(state.retryAt > Date.now(), "and asked for again later");
  }
  state.retryAt = 0;
  api.pokeSubtitles();
  await settle();
  assert.deepEqual(cues.map((c) => c.text), ["clock"]);
  assert.equal(state.url, state.wanted);
  assert.deepEqual(windows, ["plain", "clock", "clock", "clock"]);
});

test("a window that ends just before the viewer never replaces the captions there", async () => {
  // [the answer, the playhead, whether it covers it]. A window is half-open, and a complete one never ends.
  const cases = [
    ["from=0.000 until=120.000 complete=0", 120.25, false],
    ["from=0.000 until=120.000 complete=0", 120, false],
    ["from=120.500 until=240.000 complete=0", 120.25, false],
    ["from=0.000 until=120.000 complete=0", 119.75, true],
    ["from=120.000 until=240.000 complete=0", 120, true],
    ["from=0.000 until=120.000 complete=1", 120.25, true],
  ];
  for (const [answer, now, covers] of cases) {
    const why = `${answer} at ${now}`;
    let up = false;
    let clock = answer;
    const { api, remote, cues } = await timedSubtitle({
      respond: (timing) => (timing === "clock" && !up ? 502 : 200),
      note: (timing) => (timing === "clock" ? clock : "from=0.000 until=300.000 complete=0"),
    });
    const state = api.watchState.subState;
    const ask = async () => {
      state.retryAt = 0;
      api.pokeSubtitles();
      await settle();
    };
    assert.deepEqual(cues.map((c) => c.text), ["plain"]);
    remote.elementById("watch-video").currentTime = now;
    up = true;
    await ask();
    assert.deepEqual(cues.map((c) => c.text), [covers ? "clock" : "plain"], why);
    assert.equal(state.url === state.wanted, covers, why);
    if (!covers) {
      assert.ok(state.retryAt > Date.now(), `${why}: asked for again later`);
      clock = "from=60.000 until=180.000 complete=0";
      await ask();
      assert.deepEqual(cues.map((c) => c.text), ["clock"], why);
    }
  }
});

test("Original timing is remembered for the subtitle through Off and a new lease", async () => {
  const { api, windows, cues, resumed, row } = await timedSubtitle({ sync: (id) => ({ state: "timed", variant: id }) });
  await row(/Original timing/);
  assert.equal(windows.at(-1), "original");
  await row(/^Off/);
  assert.equal(cues.length, 0);
  assert.equal(api.watchState.subtitleClock, null);
  await row(/^English/);
  assert.equal(windows.at(-1), "original");
  assert.equal(cues[0].text, "original");
  assert.equal(api.watchState.subtitleClock.original, true);
  await resumed({ sync_id: "lease-2" });
  assert.equal(windows.at(-1), "original");
  assert.equal(windows.includes("lease-2"), false);
  await row(/Time to this file/);
  assert.equal(windows.at(-1), "lease-2");
  assert.equal(cues[0].text, "lease-2");
});

test("desktop layout: the header keeps the room pill clear of the centred capsule, the remote grid keeps its header row, and the seek ruler spans the Watch Here deck", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.top:has\(\.room-bar:not\(\[hidden\]\)\) \.room-row \{ grid-column: 1 \/ -1; grid-row: 2; justify-self: start; \}/);
  // The capsule is drawn over the page and ends 67px down: an active pull to refresh floats below it.
  assert.match(css, /\.ptr-indicator \{\s*position: fixed;[^}]*top: calc\(env\(safe-area-inset-top, 0px\) \+ 76px\);/);
  assert.match(css, /\.app\[data-here="true"\] \.watch-body > \.seek-ruler-band \{ grid-column: 1 \/ -1; \}/);
  assert.match(css, /:has\(#watch-ready:not\(\[hidden\]\)\) \.now \{\s*grid-column: 1 \/ -1;/);
  const js = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  assert.doesNotMatch(js, /\$\(`\$\{type\}-rail`\)\.hidden = true;/, "reset must tolerate rails the page no longer has");
});

test("ui polish: bottom toast placement, reviews desktop drawer, WebKit modal flex-basis, alert styling, and diagnostics toolbar wrap", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.toast \{[^}]*inset: auto auto calc\(env\(safe-area-inset-bottom, 0px\) \+ var\(--modebar\) \+ 12px\) 50%;/s);
  assert.match(css, /\.sheet-body \{[^}]*flex: 1 1 auto;/s, "WebKit centered modals require auto flex-basis so dialog bodies do not collapse");
  assert.match(css, /\.diag-toolbar \{[^}]*flex-wrap: nowrap;/s, "diagnostics toolbar must stay on a single row at every width");
  assert.match(css, /\.diag-copy-icon \{[^}]*width: 44px;/s, "Copy JSON must be a compact 44px square icon button");
  assert.match(css, /\.search-status\[role="alert"\] \{[^}]*color: var\(--error\);/s, "pairing and lights-out alerts must use error styling");
  assert.match(css, /\.reviews-sheet,\s*\.setup-sheet \{/s, "reviews sheet must render as a right-edge drawer on desktop");
  assert.match(css, /\.watch-sheet-label \{[^}]*color: var\(--muted\);/s, "watch sheet section labels must use readable muted text color");
});

test("openSheet promotes an already-open toast above a new modal and restores focus to the opener on close", async () => {
  const remote = await titleRemote({});
  const toastNode = remote.elementById("toast");
  let promoted = 0;
  let popoverOpen = false;
  toastNode.showPopover = () => { popoverOpen = true; promoted++; };
  toastNode.hidePopover = () => { popoverOpen = false; };
  toastNode.matches = (sel) => sel === ":popover-open" && popoverOpen;

  const opener = remote.elementById("open-setup");
  opener.isConnected = true;
  opener.focus();

  // Show a toast first, then open the Settings sheet via #open-setup.
  toastNode.showPopover();
  assert.equal(promoted, 1);
  opener.dispatch("click");
  await settle();
  const setupSheet = remote.elementById("setup-sheet");
  assert.equal(setupSheet.open, true);
  assert.equal(promoted, 2, "openSheet must re-promote an active toast above the newly opened modal");

  // Also verify focus restoration on close with a real dialog in the DOM.
  const js = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  assert.match(js, /sheetOpeners\.set\(dialog, active\)/);
  assert.match(js, /opener\.focus\(\{ preventScroll: true \}\)/);
});

test("TV-matched subtitle overlay: stage-scaled sizing, safe-area positioning, cue normalization, and single-row diagnostics", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const js = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
  assert.match(css, /\.watch-sub-layer \{[^}]*container-type: size;/s, "subtitle overlay must scale with stage height via cqh");
  assert.match(css, /--sub-size: clamp\(12\.5px, min\(4\.26cqh, 4\.6cqw\), 64px\);/, "default subtitle size must match TV 46/1080 ratio, capped by width on an upright full screen");
  assert.match(css, /max-width: min\(109\.26cqh, 100%\);/, "subtitle max-width must match TV 1180/1080 ratio");
  assert.match(css, /\.watch-stage\[data-fs-hud="true"\] \.watch-sub-layer \{ --sub-bottom: max\(19\.63cqh, 138px\);/, "subtitles must lift to TV OSD_OPEN safe rect, and clear a phone's scrubber, when fullscreen HUD is open");
  assert.match(css, /\.watch-stage:not\(\[data-native-fs="true"\]\) \.watch-video::cue \{[^}]*opacity: 0 !important;/s, "native ::cue must be hidden when Velvet overlay is active");
  assert.match(html, /id="watch-sub-size-pills"/, "subtitle sheet must mirror TV caption size controls");
  assert.match(html, /id="watch-sub-offset-minus"/, "subtitle sheet must offer timing offset controls");
  assert.match(html, /id="watch-skip-pill"/, "player stage must include Skip Intro pill");
  assert.match(html, /id="watch-fs-truth"/, "fullscreen HUD must display quality Print");
  assert.match(html, /id="diag-copy"[^>]*aria-label="Copy JSON"[^>]*title="Copy JSON"/, "Copy JSON must be an accessible icon button");
  assert.match(js, /function buildSubtitleCueElement\(/, "subtitle cues must be normalized via safe DOM builder");
  assert.match(js, /watch-stage"\)\?\.addEventListener\("pointermove"/, "desktop mouse movement in fullscreen must wake the HUD");
});

test("subtitle overlay DOM elements and Skip Intro / Retry controls are wired in Watch Here", async () => {
  const remote = await titleRemote({});
  assert.ok(remote.elementById("watch-sub-layer"), "watch-sub-layer exists in DOM");
  assert.ok(remote.elementById("watch-sub-top"), "watch-sub-top band exists in DOM");
  assert.ok(remote.elementById("watch-sub-bottom"), "watch-sub-bottom band exists in DOM");
  assert.ok(remote.elementById("watch-skip-pill"), "watch-skip-pill exists in DOM");
  assert.ok(remote.elementById("watch-retry-btn"), "watch-retry-btn exists in DOM");
  assert.ok(remote.elementById("watch-sub-size-pills"), "watch-sub-size-pills exists in DOM");
  assert.ok(remote.elementById("watch-sub-offset-val"), "watch-sub-offset-val exists in DOM");
});

test("subtitle appearance pills keep their buttons and focus when one is chosen, and arrow keys move the choice", async () => {
  const { remote } = await catchPicker(pickerRoutes());
  try {
    const box = remote.elementById("watch-sub-size-pills");
    box.querySelectorAll = () => box.children;
    remote.elementById("watch-subs").dispatch("click");
    await settle();
    const pills = [...box.children];
    const state = () => box.children.map((pill) => `${pill.textContent}:${pill.getAttribute("aria-checked")}:${pill.tabIndex}`);
    assert.deepEqual(state(), ["Small:false:-1", "Default:true:0", "Large:false:-1"]);

    pills[2].focus();
    pills[2].dispatch("click", { stopPropagation() {} });
    assert.deepEqual(state(), ["Small:false:-1", "Default:false:-1", "Large:true:0"], "the pills show the choice at once");
    assert.ok(box.children.every((pill, i) => pill === pills[i]), "the row is updated in place");
    assert.equal(remote.focused(), pills[2], "focus stays on the chosen pill");

    pills[2].click = () => pills[2].dispatch("click", { stopPropagation() {} });
    pills[1].click = () => pills[1].dispatch("click", { stopPropagation() {} });
    let prevented = false;
    box.dispatch("keydown", { key: "ArrowLeft", preventDefault() { prevented = true; } });
    assert.equal(prevented, true);
    assert.equal(remote.focused(), pills[1]);
    assert.deepEqual(state(), ["Small:false:-1", "Default:true:0", "Large:false:-1"]);
  } finally {
    remote.elementById("watch-stop").dispatch("click");
    await settle();
  }
});

test("toasts: plain ones let taps through, Watch Here ones sit at the top, and each leaves the way it came", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.match(css, /\.toast:popover-open \{ pointer-events: none; \}/);
  assert.match(css, /\.toast:popover-open:has\(\.toast-action:not\(\[hidden\]\)\) \{ pointer-events: auto; \}/);
  assert.match(css, /@starting-style \{ \.toast:popover-open \{ opacity: 0; transform: translateY\(var\(--toast-exit\)\); \} \}/);
  assert.match(css, /~ \.toast \{\s*--toast-exit: -8px;\s*inset: calc\(env\(safe-area-inset-top, 0px\) \+ 14px\) auto auto 50%;/);
  assert.match(css, /~ \.toast \{\s*inset: calc\(env\(safe-area-inset-top, 0px\) \+ 76px\) auto auto 50%;/, "desktop: below the mode bar capsule");

  for (const [exit, away] of [["8px", 1], ["-8px", -1]]) {
    const { elementById } = loadRemoteHelpers({ globals: { getComputedStyle: () => ({ getPropertyValue: () => exit }) } });
    const node = elementById("toast");
    const swipe = (dy) => {
      node.dataset.empty = "false";
      const at = (y, timeStamp) => ({ pointerId: 1, isPrimary: true, button: 0, clientY: y, timeStamp, target: node });
      node.dispatch("pointerdown", at(300, 0));
      node.dispatch("pointermove", at(300 + dy, 400));
      node.dispatch("pointerup", at(300 + dy, 400));
      return node.dataset.empty;
    };
    assert.equal(swipe(-40 * away), "false", `${exit}: a swipe back into the screen keeps it`);
    assert.equal(swipe(40 * away), "true", `${exit}: a swipe out dismisses it`);
  }
});

/** The code points a WOFF2 font maps, from its Windows BMP (format 4) cmap. */
function woff2CodePoints(file) {
  const font = fs.readFileSync(file);
  let at = 48;
  const base128 = () => {
    let value = 0;
    for (;;) {
      const byte = font[at++];
      value = value * 128 + (byte & 0x7f);
      if (!(byte & 0x80)) return value;
    }
  };
  let offset = 0;
  let cmapAt = -1;
  for (let i = 0; i < font.readUInt16BE(12); i++) {
    const flags = font[at++];
    const tag = flags & 0x3f;
    if (tag === 63) at += 4;
    const length = base128();
    // glyf (10) and loca (11) are transformed at version 0, every other table at any version but 0.
    const transformed = (tag === 10 || tag === 11) === (flags >> 6 === 0);
    const stored = transformed ? base128() : length;
    if (tag === 0) cmapAt = offset;
    offset += stored;
  }
  const cmap = brotliDecompressSync(font.subarray(at, at + font.readUInt32BE(20))).subarray(cmapAt);
  const points = new Set();
  for (let i = 0; i < cmap.readUInt16BE(2); i++) {
    const table = cmap.subarray(cmap.readUInt32BE(8 + i * 8));
    if (table.readUInt16BE(0) !== 4) continue;
    const size = table.readUInt16BE(6);
    for (let seg = 0; seg < size; seg += 2) {
      const end = table.readUInt16BE(14 + seg);
      for (let code = table.readUInt16BE(16 + size + seg); code <= end && code < 0xffff; code++) points.add(code);
    }
  }
  return points;
}

test("the static Plus Jakarta Sans and JetBrains Mono cuts carry the minus sign and arrows the controls use", () => {
  for (const cut of ["plus-jakarta-sans-regular", "plus-jakarta-sans-semibold", "plus-jakarta-sans-bold", "jetbrains-mono-medium"]) {
    const points = woff2CodePoints(path.join(HERE, `fonts/${cut}.woff2`));
    for (const char of "A0−↑↓") assert.ok(points.has(char.codePointAt(0)), `${cut} has no ${char}`);
    assert.equal(points.has(0x4e00), false, `${cut}: the reader tells missing characters apart`);
  }
});

test("TV typography and placement parity: static TV font cuts, zero faux-bold weights, and Cinema OSD order", () => {
  const html = fs.readFileSync(new URL("./index.html", import.meta.url), "utf8");
  const css = fs.readFileSync(new URL("./styles.css", import.meta.url), "utf8");

  for (const fontFile of [
    "fonts/fraunces-soft-semibold.woff2",
    "fonts/plus-jakarta-sans-regular.woff2",
    "fonts/plus-jakarta-sans-semibold.woff2",
    "fonts/plus-jakarta-sans-bold.woff2",
    "fonts/jetbrains-mono-medium.woff2",
  ]) {
    assert.ok(css.includes(fontFile), "styles.css loads TV font " + fontFile);
    assert.ok(fs.existsSync(new URL("./" + fontFile, import.meta.url)), "font file exists: " + fontFile);
  }
  assert.ok(html.includes("fonts/fraunces-soft-semibold.woff2"), "Fraunces Soft SemiBold preloaded");
  assert.ok(html.includes("fonts/jetbrains-mono-medium.woff2"), "JetBrains Mono Medium preloaded");
  assert.match(css, /font-synthesis-weight:\s*none;/, "faux-bold disabled for static TV cuts");
  assert.ok(!/font:\s*(400|500|700)\s+[^;]+var\(--font-display\)/.test(css), "every display rule maps to Fraunces 600");
  assert.ok(!/font:\s*(400|600|700)\s+[^;]+var\(--font-mono\)/.test(css), "every mono rule maps to JetBrains Mono 500");

  const timesIdx = html.indexOf('class="watch-fs-times"');
  const scrubIdx = html.indexOf('id="watch-fs-scrub"');
  const rowIdx = html.indexOf('class="watch-fs-row"');
  assert.ok(timesIdx > 0 && timesIdx < scrubIdx && scrubIdx < rowIdx, "OSD order: times -> scrub -> controls");
});

test("desktop Remote and Browse keep the same horizontal layout across tabs", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  const normalize = value => value.replace(/\s+/g, " ").trim();
  const rules = [];
  const stack = [];
  let start = 0;
  for (let i = 0; i < css.length; i++) {
    if (css[i] === "{") {
      stack.push(normalize(css.slice(start, i)));
      start = i + 1;
    } else if (css[i] === "}") {
      const selector = stack.pop();
      const body = normalize(css.slice(start, i));
      if (body && !selector.startsWith("@")) rules.push({ selector, body, media: stack.join(" ") });
      start = i + 1;
    }
  }
  const value = (selector, property) => {
    let result;
    for (const rule of rules) {
      if (!rule.selector.split(",").map(s => s.trim()).includes(selector)) continue;
      if (!["", "@media (min-width: 768px) and (min-height: 540px)", "@media (min-width: 900px) and (min-height: 540px)"].includes(rule.media)) continue;
      for (const declaration of rule.body.split(";")) {
        const colon = declaration.indexOf(":");
        if (colon > 0 && declaration.slice(0, colon).trim() === property) result = declaration.slice(colon + 1).trim();
      }
    }
    return result;
  };
  const remote = '.app[data-mode="remote"]:not([data-here="true"])';
  const browse = '.app[data-mode="browse"]';
  const here = '.app[data-here="true"]';
  assert.equal(value(remote, "max-width"), "2800px");
  assert.equal(value(remote, "max-width"), value(browse, "max-width"));
  assert.equal(value(here, "max-width"), value(browse, "max-width"));
  assert.equal(value(remote, "padding"), undefined);
  assert.equal(value(browse, "padding"), undefined);
  assert.equal(value("html", "scrollbar-gutter"), "stable");
});

test("the mode bar is never hidden, so Browse stays one tap away in a sideways Watch Here", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.doesNotMatch(css, /\.modebar(?:\[[^\]]*\])? \{[^}]*(?:display: none|visibility: hidden)/);
});

test("Retry after a stalled growing playlist asks the Brain for a new one, and is offered again when that stalls too", async (t) => {
  let up = true;
  const base = { ...SESSION, lane: "remux", playlist: "event", url: "/api/v1/watch/s1/index.m3u8", mime: 'video/mp4; codecs="avc1.640028,mp4a.40.2"' };
  const { remote, video, sent, mse, clock } = await catchRemux(t, {
    playlist: "event", start: 100, count: 1,
    overrides: {
      "POST /api/v1/watch/s1/resume": (body) => (up ? [200, { ...base, start_secs: body.position_secs, offset_secs: body.position_secs }] : [502, { error: "down" }]),
    },
  });
  const retry = remote.elementById("watch-retry-btn");
  const hold = remote.elementById("watch-hold");
  await clock.advance(28000);
  await clock.advance(28000);
  assert.match(hold.textContent, /Playback stalled here/);
  assert.equal(retry.hidden, false);
  assert.equal(sent("/resume").length, 1, "only the automatic recovery so far");

  // The Brain is down: the request goes out, fails, and Retry comes back.
  up = false;
  retry.dispatch("click");
  assert.equal(retry.hidden, true, "one tap, one attempt");
  await settle();
  assert.deepEqual(sent("/resume").map((r) => r.body), [{ position_secs: 100 }, { position_secs: 100 }]);
  assert.match(hold.textContent, /Playback stalled here/);
  assert.equal(retry.hidden, false);

  // It answers again: a new player starts where the old one stopped, and plays.
  up = true;
  const players = mse.sources.length;
  retry.dispatch("click");
  await settle();
  assert.equal(sent("/resume").length, 3);
  assert.equal(mse.sources.length, players + 1);
  mse.sources.at(-1).open();
  video.dispatch("loadedmetadata");
  await clock.advance(0);
  video.dispatch("playing");
  assert.equal(video.paused, false);
  assert.equal(hold.textContent, "");
  assert.equal(retry.hidden, true);
  assert.equal(remote.api.watchState.lane.kind, "mse");
});

test("Retry on a complete playlist or a plain file loads it again from the same moment", async (t) => {
  const vod = await catchRemux(t, { start: 40, rangeFor: fixtureRange });
  await vod.clock.advance(28000);
  await vod.clock.advance(28000);
  assert.equal(vod.remote.elementById("watch-retry-btn").hidden, false);
  const loads = vod.sent("/index.m3u8").length;
  vod.remote.elementById("watch-retry-btn").dispatch("click");
  await vod.clock.advance(0);
  assert.equal(vod.sent("/index.m3u8").length, loads + 1);
  assert.equal(vod.sent("/resume").length, 0, "a complete playlist needs no new one");
  assert.equal(vod.remote.api.watchState.pendingSeek, 40);

  const { remote, video } = await caught();
  const sources = [];
  let src = video.src;
  Object.defineProperty(video, "src", { configurable: true, get: () => src, set: (next) => { src = next; sources.push(next); } });
  video.currentTime = 4400;
  video.dispatch("error"); // the automatic recovery
  assert.equal(sources.length, 1);
  video.dispatch("error");
  const retry = remote.elementById("watch-retry-btn");
  assert.equal(retry.hidden, false);
  assert.equal(remote.elementById("watch").dataset.state, "handoff");
  retry.dispatch("click");
  assert.equal(sources.length, 2);
  assert.match(sources[1], /\/api\/v1\/watch\/s1\/file/);
  assert.equal(retry.hidden, true);
  video.dispatch("loadedmetadata");
  assert.equal(video.currentTime, 4400);
  await settle();
  video.dispatch("playing");
  assert.equal(remote.elementById("watch").dataset.state, "playing");
  assert.equal(remote.elementById("watch-hold").textContent, "");
  video.dispatch("error");
  video.dispatch("error");
  assert.equal(retry.hidden, false, "a second failure offers Retry again");
});

test("Skip Intro reads the Brain's episode marks in milliseconds and follows the viewer's skip setting", async () => {
  const marks = { segments: [
    { kind: "recap", source: "intro_db", start_ms: 10000, end_ms: 40500 },
    { kind: "intro", source: "chapter", start_ms: 60000, end_ms: 150250 },
    { kind: "credits", source: "intro_db", start_ms: 7000000, end_ms: 7400000 },
    { kind: "intro", source: "user", start_ms: null, end_ms: 90000 },
  ] };
  const start = async (mode, session = {}) => {
    const route = "GET /api/v1/series/1399/season/1/episode/1/segments";
    const watching = { ...SESSION, ...session };
    const harness = watchRemote(catchRoutes({
      "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", state: "confirmed", watch: watching }],
      "GET /api/v1/watch/s1": () => [200, watching],
      [route]: () => [200, marks],
    }));
    const { remote, video } = harness;
    if (mode) remote.api.applyPlaybackPrefs({ skip_segments: mode });
    await remote.api.connect();
    remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
    await settle();
    remote.elementById("catch-here").dispatch("click");
    await settle();
    video.dispatch("loadedmetadata");
    video.dispatch("playing");
    await settle();
    const at = (seconds) => { video.currentTime = seconds; video.dispatch("timeupdate"); return video.currentTime; };
    return { ...harness, at, pill: remote.elementById("watch-skip-pill"), label: remote.elementById("watch-skip-label"), asked: harness.calls.filter((c) => c.path.includes("/segments")) };
  };

  const ask = await start();
  assert.deepEqual(ask.asked.map((c) => c.path), ["/api/v1/series/1399/season/1/episode/1/segments?actual_duration_ms=7440000"]);
  assert.equal(ask.at(5), 5);
  assert.equal(ask.pill.hidden, true);
  assert.equal(ask.at(20), 20, "asking never moves the picture");
  assert.equal(ask.pill.hidden, false);
  assert.equal(ask.label.textContent, "Skip recap");
  ask.at(70);
  assert.equal(ask.label.textContent, "Skip intro");
  ask.pill.dispatch("click");
  assert.equal(ask.video.currentTime, 150.25);
  assert.equal(ask.pill.hidden, true);
  assert.equal(ask.at(7100), 7100);
  assert.equal(ask.pill.hidden, true, "credits are not an intro");

  const intros = await start("auto_intros");
  assert.equal(intros.at(20), 20, "a recap is left to the viewer");
  assert.equal(intros.pill.hidden, false);
  intros.video.paused = true;
  assert.equal(intros.at(61), 61, "never while paused");
  intros.video.paused = false;
  assert.equal(intros.at(61), 150.25);
  assert.equal(intros.at(70), 70, "going back into it is a choice");
  assert.equal(intros.pill.hidden, false);

  const all = await start("auto_all");
  assert.equal(all.at(20), 40.5);
  assert.equal(all.at(61), 150.25);

  const off = await start("off");
  assert.equal(off.asked.length, 0);
  assert.equal(off.at(70), 70);
  assert.equal(off.pill.hidden, true);

  const film = await start("auto_all", { media_id: "movie:603", season: undefined, episode: undefined });
  assert.equal(film.asked.length, 0);
});

test("captions on a paused picture change with their timing at once, and with the browser's own cue changes", async () => {
  const { remote, video, row, api } = await timedSubtitle();
  const { document } = remote.sandbox;
  const create = document.createElement;
  document.createElement = (tag) => {
    const node = create(tag);
    let own = "";
    Object.defineProperty(node, "textContent", {
      get: () => own || node.children.map((child) => child.textContent).join(""),
      set: (text) => { own = text; },
    });
    return node;
  };
  const shown = () => remote.elementById("watch-sub-bottom").children.map((cue) => cue.textContent);
  video.paused = true;
  video.currentTime = 121;
  video.dispatch("timeupdate");
  assert.deepEqual(shown(), ["clock"]);
  // No timeupdate from here on: the picture is paused.
  await row(/Original timing/);
  assert.deepEqual(shown(), ["original"]);
  await row(/Time to this file/);
  assert.deepEqual(shown(), ["clock"]);

  const listeners = {};
  const track = { mode: "disabled", cues: [], addCue() {}, removeCue() {}, addEventListener: (type, run) => { listeners[type] = run; } };
  video.addTextTrack = () => track;
  api.watchState.subTrack = null;
  await row(/^Off/);
  assert.deepEqual(shown(), []);
  await row(/^English/);
  video.currentTime = 200;
  listeners.cuechange();
  assert.deepEqual(shown(), []);
  video.currentTime = 121;
  listeners.cuechange();
  assert.deepEqual(shown(), ["clock"]);
});

test("the provider check button resets both of its labels, and the short one on phones is a real name", async () => {
  const probes = [];
  const { connect, remote, node } = profileFixture({
    "GET /api/v1/diagnostics": (_body, calls) => (calls.at(-1).path.includes("probe=1")
      ? new Promise((resolve) => { probes.push(resolve); })
      : [200, { slots: [], devices: [] }]),
  });
  const labels = () => [node("diag-probe-label").textContent, node("diag-probe-label-short").textContent, node("diag-probe").disabled];
  const idle = ["Run live provider checks", "Run checks", false];
  const busy = ["Checking providers…", "Checking…", true];
  await connect();
  remote.api.openSetupSheet("diagnostics");
  await settle();
  for (const reply of [[200, { slots: [], devices: [] }], [500, { error: "no" }]]) {
    node("diag-probe").dispatch("click");
    assert.deepEqual(labels(), busy);
    await settle();
    probes.pop()(reply);
    await settle();
    assert.deepEqual(labels(), idle, `after a ${reply[0]}`);
  }
  // Reopening the tab replaces a check still in flight.
  node("diag-probe").dispatch("click");
  await settle();
  remote.api.setActiveSetupTab("diagnostics", { load: true });
  assert.deepEqual(labels(), idle);
  await settle();
  probes.pop()([200, { slots: [], devices: [] }]);
  await settle();
  assert.deepEqual(labels(), idle);

  const html = fs.readFileSync(path.join(HERE, "index.html"), "utf8");
  const button = /<button[^>]*id="diag-probe"[\s\S]*?<\/button>/.exec(html)[0];
  for (const [span] of button.matchAll(/<span[^>]*>/g)) assert.doesNotMatch(span, /aria-hidden/, "whichever label shows names the button");
});

test("an Up Next episode opens with its Play label already fitted, before any detail arrives", async () => {
  const { connect, node, remote } = profileFixture({ "GET /api/v1/series/1399": () => new Promise(() => {}) });
  await connect();
  const label = node("title-play-label");
  const open = () => node("title-sheet").open;
  // A closed dialog has no layout: both widths read 0.
  Object.defineProperty(label, "clientWidth", { configurable: true, get: () => (open() ? 160 : 0) });
  Object.defineProperty(label, "scrollWidth", { configurable: true, get: () => (open() ? label.textContent.length * 8 : 0) });
  remote.api.openTitle(remote.api.titleFromItem(GOT), { season: 1, episode: 2 });
  assert.equal(label.textContent, "Play on TV · S1 E2");
  assert.match(node("title-play").getAttribute("aria-label"), /^Play on Living Room · S01 · E02/);
});

test("Watch Here and TV handoff keep the host season and the special's own progress", async () => {
  const special = { season: 0, episode: 1, title: "Bridge", display_season: 2 };
  const remote = await titleRemote({
    "/api/v1/series/1399?inline_specials=1": {
      ...GOT_DETAIL, active_season: 1, episodes: [{ season: 1, episode: 13 }],
      seasons: [{ season_number: 1 }, { season_number: 2 }],
      next_up: special,
    },
    "/api/v1/series/1399/season/2?inline_specials=1": { episodes: [special, { season: 2, episode: 1 }] },
  });
  const { api } = remote;
  const session = { media_id: GOT.id, season: 1, episode: 13, title: GOT.title };
  const target = await api.nextWatchEpisode(session);
  assert.equal(target.containerSeason, 2);
  assert.equal(api.playFields(target).display_season, 2);
  assert.equal(api.playFields(target).season, 0);
  const next = await api.nextWatchEpisode({ ...session, season: 0, episode: 1, containerSeason: 2 });
  assert.deepEqual([next.season, next.episode], [2, 1]);
  assert.equal(api.titleFromItem({ ...GOT, progress: { season: 0, episode: 1, percent: 50 } }).progressSeason, 0);
  assert.equal(api.episodeFromSeries(special, GOT.id).tag, "SP01");
  api.openTitle(api.titleFromItem(GOT));
  await w3aSettle(30);
  remote.elementById("episode-list").children[0].children[0].dispatch("click");
  assert.equal(plays(remote).at(-1).display_season, 2);
  assert.equal(plays(remote).at(-1).season, 0);
});

test("Watch Here stops at the end of Specials and leaves weekly wrestling alone", async () => {
  const special = { season: 0, episode: 5 };
  const session = { media_id: GOT.id, ...special };
  const series = { ...GOT_DETAIL, active_season: 0, episodes: [special], seasons: [{ season_number: 2 }] };
  const { api } = await titleRemote({
    "/api/v1/series/1399?inline_specials=1": series,
    "/api/v1/series/1399/season/2?inline_specials=1": { episodes: [special, { season: 2, episode: 1 }] },
  });
  assert.equal(api.formatEpisodeTag(0, 5), "Special · E5");
  assert.equal(await api.nextWatchEpisode(session), null);
  series.active_season = 1;
  const next = await api.nextWatchEpisode({ ...session, containerSeason: 1 });
  assert.deepEqual([next.season, next.episode], [2, 1]);
  series.item = { genres: ["Wrestling"] };
  assert.equal(await api.nextWatchEpisode({ ...session, containerSeason: 1 }), null);
});

test("caught special auto-advances in fullscreen with the original sleep deadline", async () => {
  const special = { ...SESSION, media_id: GOT.id, season: 0, episode: 1, display_season: 2 };
  const { remote, video } = await caught(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { state: "confirmed", watch: special }],
    "GET /api/v1/watch/s1": () => [200, special],
    "GET /api/v1/series/1399": () => [200, {
      active_season: 2, episodes: [{ season: 0, episode: 1 }, { season: 2, episode: 1 }],
    }],
    "POST /api/v1/watch": () => [200, { ...SESSION, media_id: GOT.id, sid: "s2", season: 2, episode: 1, start_secs: 0 }],
  }));
  const { api } = remote;
  assert.equal(api.watchState.session.containerSeason, 2);
  let exits = 0;
  remote.sandbox.document.fullscreenElement = remote.elementById("watch-stage");
  remote.sandbox.document.exitFullscreen = async () => { exits++; };
  video.currentTime = 1800;
  api.setSleep(15);
  const until = api.watchState.sleep.until;
  video.ended = true;
  video.dispatch("ended");
  await w3aSettle(40);
  assert.equal(api.watchState.session?.sid, "s2");
  assert.equal(api.watchState.sleep.until, until);
  assert.equal(api.watchState.sleep.bookmark, 0);
  assert.equal(exits, 0);
});

test("a superseded Watch Here advance releases fullscreen while preserving the newer start", async () => {
  const { remote } = await caught(catchRoutes());
  const { api } = remote;
  let exits = 0;
  remote.sandbox.document.fullscreenElement = remote.elementById("watch-stage");
  remote.sandbox.document.exitFullscreen = async () => { exits++; };
  const pending = api.watchHereTitle({ mediaId: GOT.id, season: 2, episode: 1 },
    { continuation: api.watchState.session });
  api.watchState.startGen++;
  assert.equal(await pending, false);
  assert.equal(exits, 1);
  assert.equal(api.watchState.busy, true);
});

/* ---------- Watch Here: a /stream.mp4 that stops before the title does (#203) ---------- */

function mp4Box(type, payload = "") {
  const body = new TextEncoder().encode(payload);
  const box = new Uint8Array(8 + body.byteLength);
  new DataView(box.buffer).setUint32(0, box.byteLength);
  box.set(new TextEncoder().encode(type), 4);
  box.set(body, 8);
  return box;
}

/**
 * The brain's `/stream.mp4` and the browser's MediaSource. `serve(from, n)` scripts the nth
 * connection: the media second `to` it reaches in ten-second fragments, and how it stops:
 * "eof" (clean), "cut" (aborted body) or "open" (until `connection.stop(how)`).
 * `endOfStream()` cuts the duration to the buffered tail, as a browser does.
 */
function streamRig(serve) {
  const connections = [];
  const sources = [];
  const clock = watchClock();
  const streamFetch = async (url, init = {}) => {
    const from = Number(new URL(url).searchParams.get("from"));
    const plan = serve(from, connections.length);
    const conn = { from, stopped: null, waiting: null };
    connections.push(conn);
    if (plan.status) return { ok: false, status: plan.status, body: { getReader() {} } };
    const chunks = plan.to === undefined ? [] : [mp4Box("ftyp"), mp4Box("moov")];
    for (let at = plan.start ?? from; at < plan.to; at += 10) {
      chunks.push(mp4Box("moof"), mp4Box("mdat", `${at} ${Math.min(at + 10, plan.to)}`));
    }
    const finishRead = ({ resolve, reject }) => {
      if (conn.stopped === "eof") resolve({ done: true, value: undefined });
      else reject(new TypeError("network error"));
    };
    conn.stop = (how) => {
      conn.stopped ??= how;
      if (conn.waiting) finishRead(conn.waiting);
      conn.waiting = null;
    };
    init.signal?.addEventListener("abort", () => conn.stop("abort"));
    if (plan.stop !== "open") conn.stopped = plan.stop;
    const read = () => new Promise((resolve, reject) => {
      if (conn.stopped !== "abort" && chunks.length) resolve({ done: false, value: chunks.shift() });
      else if (conn.stopped) finishRead({ resolve, reject });
      else conn.waiting = { resolve, reject };
    });
    return { ok: true, status: 200, body: { getReader: () => ({ read }) } };
  };
  class SourceBuffer extends EventTarget {
    updating = false;
    ranges = [];
    get buffered() {
      const merged = [];
      for (const [start, end] of [...this.ranges].sort((a, b) => a[0] - b[0])) {
        const last = merged.at(-1);
        if (last && start <= last[1]) last[1] = Math.max(end, last[1]);
        else merged.push([start, end]);
      }
      return { length: merged.length, start: (i) => merged[i][0], end: (i) => merged[i][1] };
    }
    run(change) {
      assert.equal(this.updating, false, "SourceBuffer updates are serialized");
      this.updating = true;
      queueMicrotask(() => {
        change();
        this.updating = false;
        this.dispatchEvent(new Event("updateend"));
      });
    }
    appendBuffer(bytes) {
      const text = new TextDecoder().decode(bytes);
      const mdat = text.indexOf("mdat");
      assert.ok(text.slice(4, 8) !== "moof" || mdat > 0, "only whole fragments are appended");
      this.run(() => { if (mdat > 0) this.ranges.push(text.slice(mdat + 4).split(" ").map(Number)); });
    }
    remove(_, until) {
      this.run(() => {
        this.ranges = this.ranges.filter(([, end]) => end > until).map(([start, end]) => [Math.max(start, until), end]);
      });
    }
  }
  class MediaSource extends EventTarget {
    static isTypeSupported() { return true; }
    readyState = "open";
    duration = Number.NaN;
    ends = 0;
    constructor() {
      super();
      sources.push(this);
      queueMicrotask(() => this.dispatchEvent(new Event("sourceopen")));
    }
    addSourceBuffer() { return this.buffer = new SourceBuffer(); }
    endOfStream() {
      this.ends += 1;
      this.readyState = "ended";
      const { buffered } = this.buffer;
      this.duration = buffered.length ? buffered.end(buffered.length - 1) : 0;
    }
  }
  class StreamURL extends URL {
    static createObjectURL() { return "blob:velvet"; }
    static revokeObjectURL() {}
  }
  return {
    connections, sources, clock, streamFetch,
    globals: { ...clock.globals, MediaSource, ReadableStream, URL: StreamURL },
    ends: () => sources.reduce((n, source) => n + source.ends, 0),
    wireVideo(video) {
      Object.defineProperty(video, "buffered", { configurable: true, get: () => sources.at(-1)?.buffer?.buffered ?? { length: 0 } });
      Object.defineProperty(video, "ended", { configurable: true, get: () => video.currentTime >= sources.at(-1)?.duration });
    },
  };
}

/** The feeder alone, at `video.currentTime`. */
async function feedStream(t, serve, { at = 0, eventDuration = 600, offsetSecs = 0, vod = true } = {}) {
  const rig = streamRig(serve);
  const seen = { fatal: [], outside: [], ready: 0, hls: 0 };
  const video = { currentTime: at, paused: false, seeking: false, readyState: 4, src: "" };
  rig.wireVideo(video);
  const { api } = loadRemoteHelpers({
    globals: rig.globals,
    fetchImpl: async (url, init) => {
      if (String(url).includes("/stream.mp4")) return rig.streamFetch(url, init);
      seen.hls += 1;
      return new Promise(() => {});
    },
  });
  const state = { wantsPlay: true, pendingSeek: null };
  const feeder = api.createStreamFeeder(video, {
    streamUrl: "http://127.0.0.1:7420/api/v1/watch/s1/stream.mp4?c=cap",
    src: "http://127.0.0.1:7420/api/v1/watch/s1/index.m3u8?c=cap",
    mime: "video/mp4", vod, startAt: at, offsetSecs, eventDuration,
    wantsPlay: () => state.wantsPlay,
    pendingSeek: () => state.pendingSeek,
    onReady: () => { seen.ready += 1; },
    onFatal: (err) => { seen.fatal.push(err.message); },
    onOutside: (...args) => { seen.outside.push(args); },
  });
  t.after(() => feeder.destroy());
  const playTo = async (time) => {
    video.currentTime = time;
    feeder.poke();
    await settle();
    await rig.clock.advance(300);
    await settle();
  };
  await playTo(at);
  return { ...rig, feeder, video, seen, state, playTo };
}

/** The whole player on a remux session, its first frame showing. */
async function catchStream(t, serve, { playlist = "vod", duration = 600 } = {}) {
  const rig = streamRig(serve);
  const session = {
    ...SESSION, lane: "remux", playlist, start_secs: 0, offset_secs: 0, duration_secs: duration,
    url: "/api/v1/watch/s1/index.m3u8", stream_url: "/api/v1/watch/s1/stream.mp4", mime: "video/mp4",
  };
  const harness = watchRemote(catchRoutes({
    "POST /api/v1/plans/p-catch/commit": () => [200, { plan_id: "p-catch", state: "confirmed", watch: session }],
    "GET /api/v1/watch/s1": () => [200, session],
    "POST /api/v1/watch/s1/resume": (body) => [200, { ...session, start_secs: body.position_secs, offset_secs: body.position_secs }],
    "POST /api/v1/watch/s1/audio": (body) => [200, { ...session, night_mix: body.night, start_secs: body.position_secs, offset_secs: body.position_secs }],
  }), { navigator: PIXEL, globals: rig.globals });
  const { remote, video } = harness;
  const plainFetch = remote.sandbox.fetch;
  remote.sandbox.fetch = (url, init) => (String(url).includes("/stream.mp4") ? rig.streamFetch : plainFetch)(url, init);
  rig.wireVideo(video);
  video.play = async () => {
    video.plays += 1;
    if (video.ended) video.currentTime = 0; // What a browser does to a finished video.
    video.paused = false;
  };
  await remote.api.connect();
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: PLAYING }] });
  await settle();
  remote.elementById("catch-here").dispatch("click");
  await settle();
  video.dispatch("loadedmetadata");
  await settle();
  video.dispatch("playing");
  t.after(async () => {
    remote.elementById("watch-stop").dispatch("click");
    await settle();
  });
  const playTo = async (time) => {
    video.currentTime = time;
    video.dispatch("timeupdate");
    await settle();
    await rig.clock.advance(300);
    await settle();
  };
  /** The video element takes the newest Event generation, whose media time starts at zero. */
  const attached = async () => {
    video.currentTime = 0;
    video.dispatch("loadedmetadata");
    await settle();
    video.dispatch("playing");
    await settle();
  };
  const seekTo = async (time) => {
    const scrub = remote.elementById("watch-scrub");
    scrub.value = String(time);
    scrub.dispatch("change");
    await settle();
  };
  return { ...harness, ...rig, playTo, attached, seekTo };
}

test("a stream the brain drops during a pause waits, then reconnects at the buffered tail on Play", async (t) => {
  for (const how of ["eof", "cut"]) {
    const { remote, video, connections, sources, clock, ends, playTo } = await catchStream(t, (from, n) =>
      n === 0 ? { to: 20, stop: "open" } : { to: from + 40, stop: "open" });
    await playTo(5);
    video.paused = true;
    video.dispatch("pause");
    await clock.advance(70_000);
    connections[0].stop(how);
    await settle();
    await clock.advance(600_000);
    assert.equal(ends(), 0, `${how}: a dropped stream is not the end of the title`);
    assert.equal(sources[0].duration, 600);
    assert.equal(connections.length, 1, `${how}: nothing is fetched while paused`);

    remote.elementById("watch-play").dispatch("click");
    await settle();
    assert.equal(video.paused, false);
    assert.equal(video.currentTime, 5, `${how}: Play goes on where it paused`);
    assert.deepEqual(connections.map((c) => c.from), [0, 19]);
    assert.equal(sources.length, 1, "on the same MediaSource");
    assert.equal(sources[0].buffer.buffered.length, 1, "without a gap");
    assert.ok(sources[0].buffer.buffered.end(0) >= 29);
  }
});

test("a stream cut mid-playback plays out its spare buffer, then reconnects without a gap", async (t) => {
  for (const stop of ["eof", "cut"]) {
    const { connections, sources, seen, ends, playTo } = await feedStream(t, (from, n) =>
      n === 0 ? { to: 40, stop } : { to: 600, stop: "eof" });
    await playTo(12);
    assert.equal(connections.length, 1, `${stop}: 28 s ahead needs nothing yet`);
    await playTo(16);
    assert.deepEqual(connections.map((c) => c.from), [0, 39]);
    for (let at = 20; at <= 590; at += 10) await playTo(at);
    assert.equal(connections.length, 2, `${stop}: one reconnect carried the rest`);
    assert.equal(sources[0].buffer.buffered.length, 1);
    assert.equal(ends(), 1, "and the real end still ends the video");
    assert.equal(sources[0].duration, 600);
    assert.deepEqual(seen.fatal, []);
  }
});

test("a container longer than its media ends after one reconnect finds nothing more", async (t) => {
  // 600 s claimed, 580 s of media, in ten-second GOPs.
  const { connections, sources, seen, ends, playTo, feeder, video } = await feedStream(t, (from) =>
    ({ start: Math.floor(from / 10) * 10, to: 580, stop: "eof" }), { at: 540 });
  await playTo(552);
  assert.equal(ends(), 0);
  await playTo(556);
  assert.deepEqual(connections.map((c) => c.from), [540, 579]);
  assert.equal(ends(), 1);
  assert.equal(sources[0].duration, 580);
  await playTo(579);
  assert.equal(connections.length, 2, "an ended title asks for nothing more");
  assert.deepEqual(seen.fatal, []);

  // Playing it again from the start opens a new stream.
  video.currentTime = 0;
  feeder.seeking(0);
  await playTo(0);
  assert.equal(connections.at(-1).from, 0);
  assert.equal(sources[0].buffer.buffered.start(0), 0);
});

test("a stream that keeps stopping mid-title gives up after bounded retries", async (t) => {
  for (const again of [{ stop: "eof" }, { stop: "cut" }, { status: 503 }]) {
    const { connections, clock, seen, ends, playTo } = await feedStream(t, (_, n) => n === 0 ? { to: 40, stop: "eof" } : again);
    const wait = async () => {
      for (let i = 0; i < 20; i++) {
        await clock.advance(1000);
        await settle();
      }
    };
    await playTo(20);
    await wait();
    assert.equal(connections.length, 3, "with 20 s in hand, two quick tries are enough");
    assert.deepEqual(seen.fatal, []);
    await playTo(39);
    await wait();
    assert.equal(connections.length, 5);
    assert.equal(seen.fatal.length, 1, "recovery takes over once");
    await playTo(40);
    await wait();
    assert.equal(connections.length, 5, "and the feeder rests");
    assert.equal(ends(), 0, "a failure never passes for the end");
  }

  // The session is gone: no retry can help, and HLS would restart the element at 0:00.
  const gone = await feedStream(t, (_, n) => n === 0 ? { to: 40, stop: "cut" } : { status: 404 });
  await gone.playTo(39);
  assert.equal(gone.connections.length, 2);
  assert.deepEqual(gone.seen.fatal, ["HTTP 404"]);
  assert.equal(gone.seen.hls, 0);

  // Before the first frame, HLS takes over instead.
  const unstarted = await feedStream(t, () => ({ stop: "eof" }));
  for (let i = 0; i < 20; i++) {
    await unstarted.clock.advance(1000);
    await settle();
  }
  assert.equal(unstarted.connections.length, 5);
  assert.equal(unstarted.seen.hls, 1);
  assert.equal(unstarted.seen.ready, 0);
  assert.deepEqual(unstarted.seen.fatal, []);
});

test("giving up on a stream keeps the place and offers Retry instead of a false end", async (t) => {
  const { remote, clock, ends, playTo } = await catchStream(t, (_, n) => n === 0 ? { to: 40, stop: "eof" } : { status: 404 });
  await playTo(20);
  await playTo(39);
  for (let i = 0; i < 60; i++) {
    await clock.advance(1000);
    await settle();
  }
  assert.equal(remote.elementById("watch-retry-btn").hidden, false);
  assert.equal(remote.api.watchState.pendingSeek, 39);
  assert.equal(ends(), 0);
});

test("a seek replaces a stream that is waiting to reconnect", async (t) => {
  const { connections, feeder, video, seen, state, playTo } = await feedStream(t, (from, n) =>
    n === 0 ? { to: 20, stop: "open" } : { to: from + 30, stop: "open" });
  state.wantsPlay = false;
  connections[0].stop("cut");
  await playTo(5);
  state.wantsPlay = true;
  video.currentTime = 300;
  feeder.seeking(300);
  await playTo(300);
  assert.deepEqual(connections.map((c) => c.from), [0, 300]);
  assert.deepEqual(seen.fatal, []);
});

test("an Event stream that stops early goes on through /resume, and ends when the end repeats", async (t) => {
  // 615 s claimed, 600 s of media. Each generation's media time restarts at zero.
  const { connections, sent, ends, sources, playTo, attached } = await catchStream(t, (_, n) =>
    n === 0 ? { to: 60, stop: "cut" } : { start: 0, to: n === 1 ? 542.5 : 2, stop: "eof" }, { playlist: "event", duration: 615 });
  const resumes = () => sent("/resume").map((c) => c.body.position_secs);
  await playTo(40);
  assert.deepEqual(resumes(), [], "the buffer plays out first");
  await playTo(57.5);
  assert.deepEqual(resumes(), [57.5]);
  await attached();
  for (let at = 10; at <= 530; at += 10) await playTo(at);
  await playTo(540.5);
  assert.deepEqual(resumes(), [57.5, 598]);
  await attached();
  assert.equal(connections.length, 3);
  assert.equal(ends(), 1, "the same end twice is the end of the title");
  assert.equal(sources.at(-1).duration, 2);
});

test("retries that fail near the end of a title never pass for its end", async (t) => {
  const seekNearEnd = async (again) => {
    const rig = await feedStream(t, (_, n) => n === 0 ? { to: 30, stop: "open" } : again);
    rig.video.currentTime = 598;
    rig.feeder.seeking(598);
    for (let i = 0; i < 20; i++) {
      await rig.clock.advance(1000);
      await settle();
    }
    return rig;
  };
  // Nothing plays at 598 s: not the 30 s buffered before the seek, nor the seek target itself.
  for (const again of [{ stop: "cut" }, { stop: "eof" }, { status: 503 }, { status: 404 }]) {
    const { ends, seen, sources } = await seekNearEnd(again);
    assert.equal(ends(), 0, JSON.stringify(again));
    assert.equal(sources[0].duration, 600);
    assert.equal(seen.fatal.length, 1, "the failure is reported");
  }
  // Media there is not enough either, while every connection is cut.
  const cut = await seekNearEnd({ start: 590, to: 599, stop: "cut" });
  await cut.playTo(598.5);
  assert.equal(cut.ends(), 0);
  assert.equal(cut.seen.fatal.length, 1);

  const clean = await seekNearEnd({ start: 590, to: 600, stop: "eof" });
  assert.equal(clean.ends(), 1);
  assert.equal(clean.sources[0].duration, 600);
  assert.deepEqual(clean.seen.fatal, []);
});

test("a short clip that stops early reconnects like any other", async (t) => {
  const clip = await feedStream(t, (_, n) => ({ start: 0, to: n === 0 ? 2 : 8, stop: "eof" }), { eventDuration: 8 });
  assert.deepEqual(clip.connections.map((c) => c.from), [0, 1]);
  assert.equal(clip.ends(), 1);
  assert.equal(clip.sources[0].duration, 8);

  const broken = await feedStream(t, () => ({ start: 0, to: 2, stop: "eof" }), { eventDuration: 8 });
  for (let i = 0; i < 20; i++) {
    await broken.clock.advance(1000);
    await settle();
  }
  assert.equal(broken.ends(), 0, "2 s is not the end of 8 s, however often it repeats");
  assert.equal(broken.sources[0].duration, 8);
  assert.equal(broken.seen.fatal.length, 1);

  // A rounded duration still ends at once.
  const whole = await feedStream(t, () => ({ to: 7.6, stop: "eof" }), { eventDuration: 8 });
  assert.equal(whole.connections.length, 1);
  assert.equal(whole.ends(), 1);

  // The last seconds of a long title, played by an Event generation of their own.
  for (const rest of [9, 4]) {
    const tail = await feedStream(t, () => ({ start: 0, to: 1, stop: "eof" }), { eventDuration: rest, offsetSecs: 600 - rest, vod: false });
    assert.equal(tail.ends(), 0, `${rest} s left`);
    assert.deepEqual(tail.seen.outside, [[0, 1]]);
  }
});

test("an Event title shorter than it claims ends by the whole title's allowance", async (t) => {
  // 3600 s claimed, 3540 s of media: within 5% of the title, far outside 5% of what is left.
  const { connections, sent, ends, remote, playTo, attached, seekTo } = await catchStream(t, (from, n) =>
    n === 0 ? { to: 60, stop: "open" } : { start: 0, to: 3540 - from, stop: "eof" }, { playlist: "event", duration: 3600 });
  await seekTo(3500);
  await attached();
  await playTo(37.5);
  assert.deepEqual(sent("/resume").map((c) => c.body.position_secs), [3500, 3537.5]);
  await attached();
  assert.equal(ends(), 1);
  assert.equal(connections.length, 3);
  assert.equal(sent("/resume").length, 2);
  assert.equal(remote.elementById("watch-retry-btn").hidden, true);
});

test("only automatic resumes remember where an Event stream stopped short", async (t) => {
  // Every generation stops at 60 s of 3600.
  const stopShort = async () => {
    const rig = await catchStream(t, (from) => ({ start: 0, to: 60 - from, stop: "open" }), { playlist: "event", duration: 3600 });
    rig.cut = async () => {
      rig.connections.at(-1).stop("cut");
      await settle();
    };
    await rig.playTo(57.5);
    await rig.cut();
    assert.equal(rig.sent("/resume").length, 1);
    assert.equal(rig.remote.api.watchState.shortEnd.end, 60, "an automatic resume keeps it");
    return rig;
  };
  const retry = (rig) => rig.remote.elementById("watch-retry-btn");

  // Left alone, the same stop ends in Retry; Retry starts afresh.
  const broken = await stopShort();
  await broken.attached();
  await broken.cut();
  assert.equal(broken.remote.api.watchState.shortEnd.end, 60, "and so does a recovery");
  await broken.attached();
  await broken.cut();
  assert.equal(retry(broken).hidden, false);
  assert.equal(broken.sent("/resume").length, 2, "one resume, one recovery");
  assert.equal(broken.ends(), 0);
  retry(broken).dispatch("click");
  assert.equal(broken.remote.api.watchState.shortEnd, null);
  await settle();
  await broken.attached();
  await broken.cut();
  assert.equal(retry(broken).hidden, true, "and gets its own automatic resume");
  assert.equal(broken.sent("/resume").length, 4);

  const sought = await stopShort();
  await sought.seekTo(20);
  assert.equal(sought.remote.api.watchState.shortEnd, null);
  await sought.attached();
  await sought.playTo(37.5);
  await sought.cut();
  assert.equal(sought.sent("/resume").at(-1).body.position_secs, 57.5);
  assert.equal(sought.remote.api.watchState.shortEnd.end, 60, "a plain resume again, not a recovery");

  const switched = await stopShort();
  switched.remote.api.switchAudio({ night: true }, () => "Late-night audio on");
  assert.equal(switched.remote.api.watchState.shortEnd, null);
  await settle();

  const stopped = await stopShort();
  stopped.remote.elementById("watch-stop").dispatch("click");
  await settle();
  assert.equal(stopped.remote.api.watchState.session, null);
  assert.equal(stopped.remote.api.watchState.shortEnd, null);
});

test("pausing while a reconnect backs off fetches nothing until Play", async (t) => {
  const { connections, clock, feeder, state, playTo } = await feedStream(t, (_, n) =>
    n === 0 ? { to: 40, stop: "eof" } : n === 1 ? { stop: "cut" } : { to: 600, stop: "open" });
  await playTo(20);
  assert.equal(connections.length, 2, "backing off after the first failed reconnect");
  state.wantsPlay = false;
  for (let i = 0; i < 60; i++) {
    await clock.advance(1000);
    await settle();
  }
  assert.equal(connections.length, 2);
  state.wantsPlay = true;
  feeder.poke();
  await settle();
  assert.deepEqual(connections.map((c) => c.from), [0, 39, 39]);
});

test("a seek still waiting for its media never ends the title at the buffer behind it", async (t) => {
  // 30 s claimed, 28.5 s buffered, then a seek to 29 s that gets nothing.
  const serve = (_, n) => n === 0 ? { to: 28.5, stop: "open" } : { stop: "eof" };
  for (const waiting of ["pendingSeek", "seeking"]) {
    const { connections, clock, feeder, video, seen, sources, state, ends } = await feedStream(t, serve, { eventDuration: 30 });
    video.currentTime = 29;
    if (waiting === "pendingSeek") state.pendingSeek = 29;
    else video.seeking = true;
    feeder.seeking(29);
    for (let i = 0; i < 20; i++) {
      await clock.advance(1000);
      await settle();
    }
    assert.equal(ends(), 0, waiting);
    assert.equal(sources[0].duration, 30);
    assert.deepEqual(connections.map((c) => c.from), [0, 29, 29, 29, 29, 29], "every retry asks for the seek target");
    assert.equal(seen.fatal.length, 1, "the failure is reported");
  }

  const player = await catchStream(t, serve, { duration: 30 });
  await player.seekTo(29);
  assert.equal(player.connections[1].from, 29);
  assert.equal(player.ends(), 0);
  assert.equal(player.sources[0].duration, 30);
  assert.equal(player.remote.api.watchState.pendingSeek, 29);

  // A playhead that played up to there and ran dry still ends the title.
  const dry = await feedStream(t, serve, { eventDuration: 30 });
  await dry.playTo(28.6);
  dry.connections[0].stop("eof");
  await settle();
  assert.equal(dry.ends(), 1);
});

test("pausing before the first frame holds startup retries and the HLS fallback until Play", async (t) => {
  const wait = async ({ clock }) => {
    for (let i = 0; i < 20; i++) {
      await clock.advance(1000);
      await settle();
    }
  };
  const pausedInBackoff = async (again) => {
    const rig = await feedStream(t, (_, n) => n < 2 ? { stop: "eof" } : again);
    assert.equal(rig.connections.length, 2, "startup retries at once, then backs off");
    rig.state.wantsPlay = false;
    await wait(rig);
    assert.equal(rig.connections.length, 2, "nothing is fetched while paused");
    assert.equal(rig.seen.hls, 0, "and HLS does not take over");
    rig.state.wantsPlay = true;
    rig.feeder.poke();
    await settle();
    assert.equal(rig.connections.length, 3, "Play goes on");
    return rig;
  };
  const started = await pausedInBackoff({ to: 600, stop: "open" });
  assert.equal(started.seen.ready, 1);
  assert.equal(started.seen.hls, 0);

  const broken = await pausedInBackoff({ stop: "eof" });
  await wait(broken);
  assert.equal(broken.connections.length, 5);
  assert.equal(broken.seen.hls, 1, "HLS takes over once the retries run out");
  assert.deepEqual(broken.seen.fatal, []);
});

/* ---------- Library 2.0: own tabs, Collections, folder sheets and extras ---------- */

const LIBRARY_CATEGORY = [{ id: "trending_movies", label: "Trending", group: "list", section: "movies" }];

test("Library gains a chip per own tab and one for Collections, and stays as it was without them", async () => {
  const { api } = loadRemoteHelpers();
  const keys = (library) => plain(api.shelfGroupsFor("library", [], { library })).map((group) => group.key);
  assert.deepEqual(keys({ enabled: true, sections: ["movies"] }), ["all", "movies"]);
  assert.deepEqual(keys({ enabled: true, sections: [] }), ["all", "movies", "tv", "anime"]);
  const tabs = [{ id: "kids", label: "Kids" }, { id: "den.12", label: "Concerts" }];
  assert.deepEqual(
    keys({ enabled: true, sections: ["movies", "tv"], tabs, collections: true }),
    ["all", "movies", "tv", "custom:kids", "custom:den.12", "collections"],
  );
  // With nothing else in the library, four empty shelves would come first.
  assert.deepEqual(keys({ enabled: true, sections: [], tabs: [], collections: true }), ["collections"]);

  const discovery = (library) => ({ respond: (path) => (path === "/api/v1/discovery" ? { categories: LIBRARY_CATEGORY, library } : null) });
  const { labels, tap, feeds, asked } = await openLibrary({
    facets: () => ({}),
    ...discovery({
      enabled: true,
      library_only: true,
      sections: ["movies"],
      custom_tabs: [
        { id: "kids", label: "Kids", feed: "library:custom:kids" },
        { id: "a:b", label: "Odd", feed: "library:custom:a:b" },
        null,
      ],
      has_collections: true,
    }),
  });
  assert.deepEqual(labels("shelf-groups"), ["All", "Movies", "Kids", "Collections"]);
  await tap("shelf-groups", "Kids");
  assert.equal(feeds.at(-1).feed, "library:custom:kids");
  assert.equal(asked.at(-1), "custom:kids");
  await tap("shelf-chips", "A–Z");
  assert.equal(feeds.at(-1).feed, "library:custom:kids:az");
  await tap("shelf-groups", "Collections");
  assert.equal(feeds.at(-1).feed, "library:collections:az");
  assert.equal(asked.at(-1), "collections");
});

const SHELVES = [
  { id: "date-night", label: "Date Night", feed: "library:shelf:date-night" },
  { id: "new", label: "<b>New</b>", feed: "library:shelf:new" },
];

/** A Library whose summary a test can change: what it returns is what the brain says from then on. */
async function shelfLibrary({ library = {}, ...options } = {}) {
  const now = { enabled: true, library_only: true, sections: ["movies"], ...library };
  let discoveries = 0;
  const lib = await openLibrary({
    facets: () => ({}),
    ...options,
    respond: async (path, init) => {
      const own = await options.respond?.(path, init);
      if (own || path !== "/api/v1/discovery") return own || null;
      discoveries++;
      return { categories: LIBRARY_CATEGORY, library: now };
    },
  });
  const checked = () => lib.node("library-shelves").children.filter((c) => c.getAttribute("aria-checked") === "true").map((c) => c.textContent);
  return { ...lib, now, checked, discoveries: () => discoveries };
}

test("smart playlists share one Collections tab, next to the folders, and nothing shows without them", async () => {
  const { api } = loadRemoteHelpers();
  const keys = (library) => plain(api.shelfGroupsFor("library", [], { library })).map((group) => group.key);
  const shelves = Array.from({ length: 15 }, (_, n) => ({ id: `s${n}`, label: `Shelf ${n}` }));
  assert.deepEqual(keys({ enabled: true, sections: ["movies"], shelves }), ["all", "movies", "collections"]);
  assert.deepEqual(keys({ enabled: true, sections: ["movies"], shelves: [] }), ["all", "movies"]);

  const plainLibrary = await shelfLibrary({ library: { has_collections: true } });
  await plainLibrary.tap("shelf-groups", "Collections");
  assert.equal(plainLibrary.node("library-shelves").hidden, true);
  assert.equal(plainLibrary.node("library-shelves").children.length, 0);
  assert.equal(plainLibrary.feeds.at(-1).feed, "library:collections");

  const { node, feeds, asked, tap, labels, checked } = await shelfLibrary({
    library: { has_collections: true, shelves: [...SHELVES, { id: "a:b", label: "Odd" }, null] },
  });
  assert.deepEqual(labels("shelf-groups"), ["All", "Movies", "Collections"]);
  assert.equal(node("library-shelves").hidden, true, "only under Collections");
  await tap("shelf-groups", "Collections");
  assert.equal(node("library-shelves").hidden, false);
  assert.deepEqual(labels("library-shelves"), ["Folders", "Date Night", "<b>New</b>"]);
  assert.deepEqual(checked(), ["Folders"]);
  assert.equal(feeds.at(-1).feed, "library:collections");
  const row = [...node("library-shelves").children];
  await tap("library-shelves", "Date Night");
  assert.equal(feeds.at(-1).feed, "library:shelf:date-night");
  assert.equal(asked.at(-1), "shelf:date-night");
  assert.deepEqual(checked(), ["Date Night"]);
  assert.ok(row.every((chip, at) => chip === node("library-shelves").children[at]), "the pressed chip keeps the focus");
  assert.equal(node("browse-grid").getAttribute("aria-label"), "Date Night, Shelf Order");
  node("browse-more").dispatch("click");
  await settle(25);
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:shelf:date-night", page: "2" });
  await tap("library-shelves", "Folders");
  assert.equal(feeds.at(-1).feed, "library:collections", "the way back");
  await tap("shelf-groups", "Movies");
  assert.equal(node("library-shelves").hidden, true);
});

test("without folders Collections opens its first shelf, in the order the shelf has", async () => {
  const { node, feeds, tap, pick, labels, checked } = await shelfLibrary({
    library: { shelves: SHELVES },
    facets: () => ({ genres: ["Drama"] }),
  });
  await tap("shelf-chips", "A–Z");
  assert.equal(feeds.at(-1).feed, "library:all:az");
  await tap("shelf-groups", "Collections");
  assert.deepEqual(labels("library-shelves"), ["Date Night", "<b>New</b>"]);
  assert.deepEqual(checked(), ["Date Night"]);
  assert.deepEqual(labels("shelf-chips"), ["Shelf Order", "Recently Added", "A–Z"]);
  assert.equal(feeds.at(-1).feed, "library:shelf:date-night", "A–Z was picked for the rest of the Library");
  await tap("shelf-chips", "Recently Added");
  assert.equal(feeds.at(-1).feed, "library:shelf:date-night:recent");
  await pick("library-genre", "Drama");
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:shelf:date-night:recent", page: "1", genre: "Drama" });
  await tap("library-shelves", "<b>New</b>");
  assert.equal(feeds.at(-1).feed, "library:shelf:new", "each shelf starts in its own order");
  await tap("shelf-groups", "Movies");
  assert.equal(feeds.at(-1).feed, "library:movies:az");
  await tap("shelf-groups", "Collections");
  assert.equal(feeds.at(-1).feed, "library:shelf:new", "the shelf that was open");
  assert.equal(node("library-shelves").hidden, false);
});

test("watching something refreshes the open shelf, and shelves that run empty or fill again come and go", async () => {
  const film = (n) => ({ id: `movie:${n}`, kind: "movie", title: `Film ${n}` });
  let left = [1, 2];
  const lib = await shelfLibrary({
    library: { shelves: SHELVES, has_collections: true },
    items: () => left.map(film),
  });
  const { remote, node, feeds, now, tap, labels, checked } = lib;
  await remote.api.connect();
  await settle(25);
  const shown = () => plain(node("browse-grid").children.map((li) => li.dataset.id));
  const changed = async () => {
    remote.socket.receive({ type: "watched_changed", media_id: "movie:1", scope: "title", watched: true });
    await settle(25);
  };
  await tap("shelf-groups", "Collections");
  await tap("library-shelves", "<b>New</b>");
  left = [2];
  let before = feeds.length;
  await changed();
  assert.deepEqual(plain(feeds.slice(before)), [{ feed: "library:shelf:new", page: "1" }], "asked for once");
  assert.deepEqual(shown(), ["movie:2"]);

  // Another shelf has nothing left. The open one stands.
  now.shelves = SHELVES.slice(1);
  before = feeds.length;
  await changed();
  assert.equal(feeds.length, before + 1);
  assert.deepEqual(labels("library-shelves"), ["Folders", "<b>New</b>"]);
  assert.deepEqual(checked(), ["<b>New</b>"]);

  // Now the open one: what is left of the tab opens instead.
  delete now.shelves;
  left = [];
  await changed();
  assert.equal(feeds.at(-1).feed, "library:collections");
  assert.equal(node("library-shelves").hidden, true);

  // From any place in the Library, one that has something again is back, and the grid stays.
  await tap("shelf-groups", "Movies");
  now.shelves = SHELVES;
  before = feeds.length;
  await changed();
  assert.equal(feeds.length, before);
  await tap("shelf-groups", "Collections");
  assert.deepEqual(labels("library-shelves"), ["Folders", "Date Night", "<b>New</b>"]);
});

test("a shelf that is empty says so, and removing a title from history asks for it again", async () => {
  const film = { id: "movie:1", kind: "movie", title: "Film", runtime_mins: 100, progress: { position_secs: 1800, duration_secs: 6000 } };
  let items = [film];
  const { remote, node, feeds, tap } = await shelfLibrary({
    library: { shelves: SHELVES },
    items: () => items,
    respond: (path) => (path === "/api/v1/history/remove" ? { removal_id: "r1" } : null),
  });
  await tap("shelf-groups", "Collections");
  remote.api.openTitle(remote.api.titleFromItem(film));
  await settle(25);
  const before = feeds.length;
  items = [];
  node("title-remove-history").dispatch("click");
  await settle(25);
  assert.deepEqual(plain(feeds.slice(before)), [{ feed: "library:shelf:date-night", page: "1" }]);
  assert.match(node("browse-status").textContent, /Nothing on this shelf right now/);
});

const watchedSomething = { type: "watched_changed", media_id: "movie:1", scope: "title", watched: true };

test("a playlist that starts out empty turns up with its first title, and nothing asks without a Library", async () => {
  const { remote, feeds, now, tap, labels, discoveries } = await shelfLibrary();
  await remote.api.connect();
  await settle(25);
  const before = feeds.length;
  now.shelves = SHELVES.slice(0, 1);
  remote.socket.receive(watchedSomething);
  await settle(25);
  assert.equal(feeds.length, before, "the grid stays");
  await tap("shelf-groups", "Collections");
  assert.deepEqual(labels("library-shelves"), ["Date Night"]);

  now.enabled = false;
  remote.socket.receive(watchedSomething);
  await settle(25);
  const asked = discoveries();
  remote.socket.receive(watchedSomething);
  await settle(25);
  assert.equal(discoveries(), asked);
});

test("what is watched while the shelves load is asked about once more, however much it was", async () => {
  let gate = null;
  let asked = 0;
  let current;
  const lib = await shelfLibrary({
    library: { shelves: SHELVES, has_collections: true },
    respond: async (path) => {
      if (path !== "/api/v1/discovery") return null;
      asked++;
      // Answered from what was so when it was asked.
      const library = { ...current?.now };
      if (!gate) return null;
      await gate.promise;
      return { categories: LIBRARY_CATEGORY, library };
    },
  });
  current = lib;
  const { remote, now, tap, labels } = lib;
  await remote.api.connect();
  await settle(25);
  await tap("shelf-groups", "Collections");
  gate = Promise.withResolvers();
  const before = asked;
  remote.socket.receive(watchedSomething);
  await settle(5);
  assert.equal(asked, before + 1);
  now.shelves = SHELVES.slice(1);
  for (let n = 0; n < 3; n++) remote.socket.receive(watchedSomething);
  await settle(5);
  assert.equal(asked, before + 1, "not while one is under way");
  const first = gate;
  gate = null;
  first.resolve();
  await settle(25);
  assert.equal(asked, before + 2);
  assert.deepEqual(labels("library-shelves"), ["Folders", "<b>New</b>"]);
});

test("watching something settles what the open shelf is narrowed to before its page is asked for", async () => {
  let genres = ["Drama", "Noir"];
  let gate = null;
  const { remote, node, feeds, asked, tap, pick, labels } = await shelfLibrary({
    library: { shelves: SHELVES },
    facets: async () => {
      await gate?.promise;
      return { genres };
    },
  });
  await remote.api.connect();
  await settle(25);
  await tap("shelf-groups", "Collections");
  await pick("library-genre", "Noir");
  assert.equal(feeds.at(-1).genre, "Noir");
  // The last noir was watched.
  genres = ["Drama"];
  gate = Promise.withResolvers();
  const before = [feeds.length, asked.length];
  remote.socket.receive(watchedSomething);
  await settle(25);
  assert.equal(asked.length, before[1] + 1);
  assert.equal(asked.at(-1), "shelf:date-night");
  assert.equal(feeds.length, before[0], "not with a genre that may be gone");
  gate.resolve();
  await settle(25);
  assert.deepEqual(plain(feeds.slice(before[0])), [{ feed: "library:shelf:date-night", page: "1" }]);
  assert.equal(node("library-genre").value, "");
  assert.deepEqual(labels("library-genre"), ["Genre", "Drama"]);

  // One that is still there stays picked.
  await pick("library-genre", "Drama");
  const then = feeds.length;
  remote.socket.receive(watchedSomething);
  await settle(25);
  assert.deepEqual(plain(feeds.slice(then)), [{ feed: "library:shelf:date-night", page: "1", genre: "Drama" }]);
});

test("coming back to Browse refreshes the open shelf where it was, and no other feed", async () => {
  let down = false;
  const films = new Map([["1", ["a", "b"]], ["2", ["c", "d"]]]);
  const { node, feeds, asked, tap } = await shelfLibrary({
    library: { shelves: SHELVES, has_collections: true },
    items: ({ page }) => {
      if (down) throw new Error("offline");
      return (films.get(page) || []).map((id) => ({ id: `movie:${id}`, kind: "movie", title: id }));
    },
  });
  const shown = () => plain(node("browse-grid").children.map((li) => li.dataset.id.slice("movie:".length)));
  const revisit = async () => {
    node("mode-remote").dispatch("click");
    await settle(5);
    node("mode-browse").dispatch("click");
    await settle(25);
  };
  let before = feeds.length;
  await revisit();
  assert.equal(feeds.length, before, "My Library stays as it is");
  await tap("shelf-groups", "Collections");
  await tap("library-shelves", "Date Night");
  node("browse-more").dispatch("click");
  await settle(25);
  assert.deepEqual(shown(), ["a", "b", "c", "d"]);

  films.set("1", ["b", "c"]);
  films.set("2", ["d", "e"]);
  before = feeds.length;
  const facets = asked.length;
  await revisit();
  assert.deepEqual(shown(), ["b", "c", "d", "e"], "every page that was open");
  assert.deepEqual(plain(feeds.slice(before)).map(({ page }) => page), ["1", "2"]);
  assert.deepEqual(asked.slice(facets), ["shelf:date-night"]);

  down = true;
  await revisit();
  assert.deepEqual(shown(), ["b", "c", "d", "e"], "no answer changes nothing");
});

test("a narrowed shelf with nothing on it keeps saying so, and the way out, while it is asked for again", async () => {
  let gate = null;
  let down = false;
  let items = [];
  const { remote, node, feeds, tap } = await shelfLibrary({
    library: { shelves: SHELVES },
    items: () => items,
    respond: async (path) => {
      if (!path.startsWith("/api/v1/feed/library")) return null;
      await gate?.promise;
      if (down) throw new Error("offline");
      return null;
    },
  });
  await remote.api.connect();
  await settle(25);
  await tap("shelf-groups", "Collections");
  await tap("library-watch", "Unwatched");
  const saysSo = (when) => {
    assert.equal(node("browse-status").textContent, "No titles match these filters.", when);
    assert.equal(node("browse-unfilter").hidden, false, when);
    assert.equal(node("browse-retry").hidden, true, when);
  };
  saysSo("at first");

  gate = Promise.withResolvers();
  down = true;
  remote.socket.receive(watchedSomething);
  await settle(25);
  saysSo("while asking");
  gate.resolve();
  await settle(25);
  saysSo("without an answer");

  // An answer does change it.
  gate = null;
  down = false;
  items = [{ id: "movie:1", kind: "movie", title: "Dune" }];
  remote.socket.receive(watchedSomething);
  await settle(25);
  assert.equal(node("browse-grid").children.length, 1);
  assert.equal(node("browse-status").textContent, "");
  assert.equal(node("browse-unfilter").hidden, true);

  items = [];
  remote.socket.receive(watchedSomething);
  await settle(25);
  saysSo("once it is empty again");
  node("browse-unfilter").dispatch("click");
  await settle(25);
  assert.deepEqual(plain(feeds.at(-1)), { feed: "library:shelf:date-night", page: "1" });
  assert.equal(node("browse-unfilter").hidden, true);
});

test("pages of a shelf that changed while they were asked for are never shown together", async () => {
  const before = ["a", "b", "c", "d", "e"];
  const after = ["b", "c", "d", "e"];
  // What each request for a page is answered from, in turn. The last one stays.
  let shelf = { 1: [before], 2: [before] };
  let counts = true;
  let asks = [];
  const { remote, node, tap } = await shelfLibrary({
    library: { shelves: SHELVES },
    page: ({ page }) => {
      asks.push(page);
      const versions = shelf[page];
      const ids = versions.length > 1 ? versions.shift() : versions[0];
      const at = (Number(page) - 1) * 2;
      return {
        page: Number(page),
        has_more: ids.length > at + 2,
        ...(counts && { total_results: ids.length }),
        items: ids.slice(at, at + 2).map((id) => ({ id: `movie:${id}`, kind: "movie", title: id })),
      };
    },
  });
  await remote.api.connect();
  await settle(25);
  const shown = () => plain(node("browse-grid").children.map((li) => li.dataset.id.slice("movie:".length)));
  const refresh = async (versions) => {
    shelf = versions;
    asks = [];
    remote.socket.receive(watchedSomething);
    await settle(50);
  };
  await tap("shelf-groups", "Collections");
  node("browse-more").dispatch("click");
  await settle(25);
  assert.deepEqual(shown(), ["a", "b", "c", "d"]);

  // `a` went after the first page was made: `c` is on neither.
  await refresh({ 1: [before, after], 2: [after] });
  assert.deepEqual(shown(), ["b", "c", "d", "e"]);
  assert.deepEqual(asks, ["1", "2", "1", "2"]);
  assert.equal(node("browse-more").hidden, true);

  // `x` came in front after the first page was made: `b` is on both, and nothing counts them.
  counts = false;
  const more = ["x", ...before];
  await refresh({ 1: [before, more], 2: [more] });
  assert.deepEqual(shown(), ["x", "a", "b", "c"]);
  assert.deepEqual(asks, ["1", "2", "1", "2"]);
  counts = true;

  // One that never settles starts over from its first page, and can be paged on from there.
  await refresh({ 1: [before], 2: [after] });
  assert.deepEqual(asks, ["1", "2", "1", "2", "1", "2", "1"]);
  assert.deepEqual(shown(), ["a", "b"]);
  assert.equal(node("browse-more").hidden, false);
  shelf = { 2: [before] };
  node("browse-more").dispatch("click");
  await settle(25);
  assert.equal(asks.at(-1), "2");
  assert.deepEqual(shown(), ["a", "b", "c", "d"]);
});

test("a shelf that is gone and comes back takes nobody away from the folders", async () => {
  const { remote, feeds, now, tap, checked } = await shelfLibrary({
    library: { shelves: SHELVES, has_collections: true },
  });
  await remote.api.connect();
  await settle(25);
  const changed = async (shelves) => {
    now.shelves = shelves;
    remote.socket.receive(watchedSomething);
    await settle(25);
  };
  await tap("shelf-groups", "Collections");
  await tap("library-shelves", "<b>New</b>");
  await tap("shelf-chips", "A–Z");
  await tap("shelf-groups", "Movies");
  // Gone while the viewer is elsewhere, and back before they look.
  await changed(SHELVES.slice(0, 1));
  await changed(SHELVES);
  await tap("shelf-groups", "Collections");
  assert.deepEqual(checked(), ["Folders"]);
  assert.equal(feeds.at(-1).feed, "library:collections");
  await tap("library-shelves", "<b>New</b>");
  assert.equal(feeds.at(-1).feed, "library:shelf:new", "in its own order again");

  await changed([]);
  assert.equal(feeds.at(-1).feed, "library:collections");
  const before = feeds.length;
  await changed(SHELVES);
  assert.equal(feeds.length, before);
  assert.deepEqual(checked(), ["Folders"]);
});

test("the next viewer sees nothing of the last one's shelves", async () => {
  let gate = null;
  const { remote, node, feeds, now, tap, labels } = await shelfLibrary({
    library: { shelves: SHELVES },
    respond: async (path) => {
      if (path === "/api/v1/discovery") await gate?.promise;
      return null;
    },
  });
  const room = (audience) => remote.socket.receive({ type: "device_list", devices: [{ ...TV, now_playing: null, audience }] });
  await remote.api.connect();
  room({ kind: "everyone" });
  await settle(25);
  await tap("shelf-groups", "Collections");
  await tap("library-shelves", "<b>New</b>");
  assert.match(node("browse-grid").getAttribute("aria-label"), /New/);
  now.shelves = SHELVES.slice(0, 1);
  gate = Promise.withResolvers();
  room(ALEX_AUDIENCE);
  const before = feeds.length;
  const nothingLeft = () => {
    for (const row of ["shelf-groups", "library-shelves", "shelf-chips"]) assert.equal(node(row).children.length, 0, row);
    assert.equal(node("library-shelves").hidden, true);
    assert.equal(node("browse-grid").getAttribute("aria-label"), "Titles");
  };
  nothingLeft();
  await settle(25);
  // Nothing comes back while the next viewer's own are still loading.
  remote.api.selectSection("library", { force: true });
  await settle(25);
  nothingLeft();
  assert.equal(feeds.length, before);
  gate.resolve();
  await settle(25);
  assert.equal(feeds.at(-1).feed, "library:all");
  await tap("shelf-groups", "Collections");
  assert.deepEqual(labels("library-shelves"), ["Date Night"]);
  assert.equal(feeds.at(-1).feed, "library:shelf:date-night");
});

const FOLDER = { id: "collection:local:clips:0123456789abcdef", kind: "movie", title: "Italy", overview: "3 videos" };
const FOLDER_PATH = `GET /api/v1/library/collection/${encodeURIComponent(FOLDER.id)}`;
const CLIPS = [
  { media_id: "local:a", title: "Clip 2", filename: "Clip 2.mp4", duration_secs: 95, added_at: "2026-01-02T00:00:00Z", still_path: "/api/v1/artwork/landscape/a.webp" },
  { media_id: "local:b", title: "Clip 10", filename: "Clip 10.mp4", duration_secs: 600, added_at: "2026-03-01T00:00:00Z",
    progress: { media_id: "local:b", position_secs: 120, duration_secs: 600, percent: 20, watched: false } },
  { media_id: "local:c", title: "", filename: "raw.mp4", added_at: "2026-02-01T00:00:00Z",
    progress: { media_id: "local:c", position_secs: 50, duration_secs: 50, percent: 100, watched: true } },
];
const rowsOf = (node) => node.children.map((row) => textOf(byClass(row, "episode-text")[0]));

test("a folder card opens its files, sorted by name or date, as the viewer of the room", async () => {
  let headers;
  const { remote, node, connect } = profileFixture({
    [FOLDER_PATH]: (_body, _calls, init) => {
      headers = init.headers;
      return [200, { id: FOLDER.id, title: "Italy 2024", count: 3, items: CLIPS }];
    },
  });
  await connect(ALEX_AUDIENCE);
  const sheet = node("collection-sheet");
  remote.api.openTitle(remote.api.titleFromItem(FOLDER));
  assert.equal(sheet.open, true);
  assert.equal(node("title-sheet").open, false);
  assert.equal(node("collection-heading").textContent, "Italy");
  await settle();
  assert.equal(headers["X-Velvet-Device"], TV.device_id);
  assert.equal(headers["X-Velvet-Profile"], ALEX.id);
  assert.equal(node("collection-heading").textContent, "Italy 2024");
  assert.equal(node("collection-count").textContent, "3 videos");
  const list = node("collection-list");
  const rows = rowsOf(list);
  assert.match(rows[0], /^Clip 2 1:35$/);
  assert.match(rows[1], /^Clip 10 10:00 · Stopped at 2:00/);
  assert.match(rows[2], /^raw\.mp4 Watched$/);
  assert.equal(list.children[2].dataset.watched, "true");
  assert.equal(byClass(list.children[0], "clip-still").length, 1);
  assert.equal(byClass(list.children[1], "clip-still").length, 0);

  const sort = (value) => node("collection-sort").dispatch("click", { target: { dataset: { sort: value } } });
  sort("recent");
  assert.deepEqual(plain(list.children.map((row) => row.dataset.key)), ["local:b", "local:c", "local:a"]);
  sort("az");
  assert.deepEqual(plain(list.children.map((row) => row.dataset.key)), ["local:a", "local:b", "local:c"]);

  // Someone else in the room must not see it, nor get an answer still on its way.
  remote.socket.receive({ type: "device_list", devices: [{ ...TV, audience: null }] });
  await settle();
  assert.equal(sheet.open, false);
  assert.equal(list.children.length, 0);
});

test("a clip plays straight away on the TV, asks when there is a place to resume, and can be marked watched", async () => {
  const marked = [];
  let refuse = false;
  const { remote, node, connect } = profileFixture({
    [FOLDER_PATH]: () => [200, { id: FOLDER.id, title: "Italy", count: 3, items: CLIPS }],
    "POST /api/v1/watched": (body) => {
      marked.push(body);
      return refuse ? [500, { error: "x" }] : [200, {}];
    },
  });
  await connect(null);
  await new Promise((resolve) => setTimeout(resolve, 900)); // past the grace after the TV appeared
  remote.api.openTitle(remote.api.titleFromItem(FOLDER));
  await settle();
  const list = node("collection-list");
  const play = (at) => byClass(list.children[at], "episode-play")[0];
  const plays = () => plain(remote.socket.sent.filter((message) => message.type === "play_media" || message.command === "play_media"));
  play(0).dispatch("click");
  assert.equal(plays().length, 1, JSON.stringify(remote.socket.sent));
  assert.equal(plays()[0].media_id, "local:a");
  assert.equal(node("resume-sheet").open, false);
  play(1).dispatch("click");
  assert.equal(plays().length, 1);
  assert.equal(node("resume-sheet").open, true);

  const check = byClass(list.children[0], "episode-watched")[0];
  assert.equal(check.getAttribute("aria-label"), "Mark Clip 2 watched");
  check.dispatch("click");
  await settle();
  assert.equal(list.children[0].dataset.watched, "true");
  assert.equal(marked[0].media_id, "local:a");
  assert.equal(marked[0].scope, "title");
  assert.equal(marked[0].watched, true);
  refuse = true;
  check.dispatch("click");
  await settle();
  assert.equal(list.children[0].dataset.watched, "true", "a refused change is taken back");
});

test("a folder that is gone says so, and one that failed can be tried again", async () => {
  let answer = [404, { error: "collection not found" }];
  const { remote, node, connect } = profileFixture({ [FOLDER_PATH]: () => answer });
  await connect(null);
  const open = async () => {
    remote.api.openTitle(remote.api.titleFromItem(FOLDER));
    await settle();
  };
  await open();
  assert.match(node("collection-status").textContent, /isn’t in your library/);
  assert.equal(node("collection-retry").hidden, true);
  answer = [500, { error: "x" }];
  await open();
  assert.match(node("collection-status").textContent, /Couldn’t load/);
  assert.equal(node("collection-retry").hidden, false);
  answer = [200, { id: FOLDER.id, title: "Italy", count: 1, items: CLIPS.slice(0, 1) }];
  node("collection-retry").onclick();
  await settle();
  assert.equal(node("collection-list").children.length, 1);
  assert.equal(node("collection-sort").hidden, true, "one file needs no order");
  assert.equal(node("collection-status").textContent, "");
});

test("extras of a film and of a show are on the title sheet, and leave with the title", async () => {
  const extras = [
    { id: "local:x1", title: "Making of", kind: "behind_the_scenes", duration_secs: 1500 },
    { id: "local:x2", title: "<b>Teaser</b>", kind: "something new" },
  ];
  const { remote, node, connect } = profileFixture({
    "GET /api/v1/media/movie%3A603": () => [200, { ...MATRIX, extras }],
    "GET /api/v1/series/1399": () => [200, { ...GOT_DETAIL, extras: extras.slice(0, 1) }],
    "GET /api/v1/media/movie%3A1": () => [200, { id: "movie:1", kind: "movie", title: "Dune" }],
  });
  await connect(null);
  const open = async (item) => {
    remote.api.openTitle(remote.api.titleFromItem(item));
    await settle();
  };
  await open(MATRIX);
  assert.equal(node("title-extras").hidden, false);
  assert.deepEqual(plain(rowsOf(node("extras-list"))), ["Making of Behind the scenes · 25:00", "<b>Teaser</b>"]);
  await open({ id: "movie:1", kind: "movie", title: "Dune" });
  assert.equal(node("title-extras").hidden, true);
  assert.equal(node("extras-list").children.length, 0);
  await open(GOT);
  assert.equal(node("extras-list").children.length, 1);
});

test("a Videos library says where its folders are, moves to its own tab, and asks for no matches", async (t) => {
  let own = false;
  const lib = () => ({ ...LIB_ONLINE, id: "clips", name: "Clips", kind: "videos", own_tab: own, counts: { indexed_files: 40, matched_files: 0, missing_files: 0 } });
  const { api, calls, sections, remote } = sourcesRemote({
    "GET /api/v1/setup/local-libraries": () => jsonReply(200, { libraries: [lib()], config_writable: true, os: "linux" }),
    "PATCH /api/v1/setup/local-libraries/clips": (body) => {
      own = body.own_tab;
      return jsonReply(200, { library: lib(), needs_setup: false, setup_completed: false });
    },
  });
  remote.elementById("setup-sheet").showModal();
  t.after(() => api.resetSourceForms());
  await api.loadSource("libraries");
  const card = () => byClass(sections.libraries, "source-card")[0];
  assert.match(textOf(card()), /40 files/);
  assert.doesNotMatch(textOf(card()), /matched/);
  const toggle = () => byAction(card(), "tab");
  assert.equal(toggle().getAttribute("aria-checked"), "false");
  assert.match(textOf(toggle()), /under Collections/);
  toggle().dispatch("click");
  await settle();
  assert.equal(toggle().getAttribute("aria-checked"), "true");
  assert.match(textOf(toggle()), /only in that tab/);
  toggle().dispatch("click");
  await settle();
  assert.deepEqual(plain(calls.filter((c) => c.method === "PATCH").map((c) => c.body)), [{ own_tab: true }, { own_tab: false }]);
});

test("each library of a media server can have its own tab, by key, unless the host manages the server", async () => {
  const entries = [{ key: "7", name: "Movies" }, { key: "9", name: "Home Videos" }];
  let server = { ...SERVER_JELLY, library_entries: entries, tab_libraries: ["home videos"] };
  const { api, calls, sections } = sourcesRemote({
    "GET /api/v1/setup/adapters": () => jsonReply(200, { adapters: [server] }),
    "POST /api/v1/setup/adapters": (body) => {
      server = { ...server, tab_libraries: body.tab_libraries };
      return jsonReply(200, { adapter: server });
    },
  });
  await api.loadSource("servers");
  const toggle = (key) => byAction(byClass(sections.servers, "source-card")[0], `tab-${key}`);
  // A name written by hand counts as well.
  assert.equal(toggle("9").getAttribute("aria-checked"), "true");
  assert.equal(toggle("7").getAttribute("aria-checked"), "false");
  toggle("7").dispatch("click");
  await settle();
  const sent = () => plain(calls.filter((c) => c.method === "POST").at(-1).body);
  assert.deepEqual(sent(), { id: SERVER_JELLY.id, tab_libraries: ["7", "9"], validate: false });
  assert.equal(toggle("7").getAttribute("aria-checked"), "true");
  toggle("9").dispatch("click");
  await settle();
  assert.deepEqual(sent().tab_libraries, ["7"]);

  server = { ...server, managed_on_host: true };
  await api.loadSource("servers");
  assert.equal(toggle("7").disabled, true);
  assert.match(textOf(byClass(sections.servers, "source-card")[0]), /tab_libraries/);
});

test("moving a library to its own tab asks for the open Library grid again, and a refused change asks for nothing", async (t) => {
  let own = false;
  let refuse = false;
  let asked = 0;
  const lib = () => ({ ...LIB_ONLINE, id: "kids", name: "Kids", own_tab: own });
  const moved = { id: "movie:7", kind: "movie", title: "Bambi" };
  const { remote, node, feeds } = await openLibrary({
    facets: () => ({}),
    items: () => (own ? [] : [moved]),
    respond: async (path, init) => {
      if (path === "/api/v1/setup/local-libraries") return { libraries: [lib()], config_writable: true, os: "linux" };
      if (path === "/api/v1/setup/local-libraries/kids") {
        if (refuse) throw new Error("offline");
        own = JSON.parse(init.body).own_tab;
        return { library: lib(), needs_setup: false, setup_completed: false };
      }
      if (path !== "/api/v1/discovery") return null;
      asked++;
      const custom_tabs = own ? [{ id: "kids", label: "Kids", feed: "library:custom:kids" }] : [];
      return { categories: LIBRARY_CATEGORY, library: { enabled: true, library_only: true, sections: ["movies"], custom_tabs } };
    },
  });
  const { api } = remote;
  const [libraries] = api.ensureSourceSections();
  t.after(() => api.resetSourceForms());
  await api.loadSource("libraries");
  const toggle = async () => {
    byAction(byClass(libraries, "source-card")[0], "tab").dispatch("click");
    await settle(25);
  };
  const shown = () => textOf(node("browse-grid"));
  assert.match(shown(), /Bambi/);
  let before = feeds.length;
  await toggle();
  assert.equal(own, true);
  assert.equal(feeds.length, before + 1);
  assert.equal(feeds.at(-1).feed, "library:all");
  assert.doesNotMatch(shown(), /Bambi/, "it is only in its own tab now");
  await toggle();
  assert.match(shown(), /Bambi/);

  // Nothing moved: the grid and its scroll position stand.
  before = feeds.length;
  api.invalidateBrowseShelves();
  await settle(25);
  assert.equal(feeds.length, before);

  refuse = true;
  const discoveries = asked;
  await toggle();
  assert.equal(own, false);
  assert.deepEqual([feeds.length, asked], [before, discoveries]);
});

test("a name shared with a library past the last switch keeps both tabs", async () => {
  const entries = Array.from({ length: 65 }, (_, n) => ({ key: String(n + 1), name: n % 64 ? `Library ${n + 1}` : "Family" }));
  let server = { ...SERVER_JELLY, library_entries: entries, tab_libraries: ["Family"] };
  const sent = [];
  const { api, sections } = sourcesRemote({
    "GET /api/v1/setup/adapters": () => jsonReply(200, { adapters: [server] }),
    "POST /api/v1/setup/adapters": (body) => {
      sent.push(body.tab_libraries);
      server = { ...server, tab_libraries: body.tab_libraries };
      return jsonReply(200, { adapter: server });
    },
  });
  await api.loadSource("servers");
  const toggle = async (key) => {
    byAction(byClass(sections.servers, "source-card")[0], `tab-${key}`).dispatch("click");
    await settle();
  };
  await toggle("2");
  assert.deepEqual(plain(sent.at(-1)), ["1", "2", "65"]);
  await toggle("1");
  assert.deepEqual(plain(sent.at(-1)), ["2", "65"]);
});

test("a tab of a library that isn't listed right now survives changing another one", async () => {
  const entries = Array.from({ length: 65 }, (_, n) => ({ key: String(n), name: `Library ${n}` }));
  let server = { ...SERVER_JELLY, library_entries: entries, tab_libraries: ["64", "Away", "library 3"] };
  const sent = [];
  const { api, sections } = sourcesRemote({
    "GET /api/v1/setup/adapters": () => jsonReply(200, { adapters: [server, { ...server, id: "nas", kind: "webdav" }] }),
    "POST /api/v1/setup/adapters": (body) => {
      sent.push(body.tab_libraries);
      server = { ...server, tab_libraries: body.tab_libraries };
      return jsonReply(200, { adapter: server });
    },
  });
  await api.loadSource("servers");
  const toggle = async (key) => {
    byAction(byClass(sections.servers, "source-card")[0], `tab-${key}`).dispatch("click");
    await settle();
  };
  await toggle("7");
  assert.deepEqual(plain(sent.at(-1)), ["3", "7", "64", "Away"]);
  await toggle("3");
  assert.deepEqual(plain(sent.at(-1)), ["7", "64", "Away"]);
  // The folders of a WebDAV server are no libraries.
  assert.ok(!byAction(byClass(sections.servers, "source-card")[1], "tab-7"));
});
