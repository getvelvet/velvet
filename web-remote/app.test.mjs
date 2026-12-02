import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");

/**
 * `dom: true` gives elements a tiny live tree: children, `contains`, focus
 * (`document.activeElement`, lost when a focused node's parent is replaced,
 * as in a browser), stable `querySelector` children, and dialogs that open
 * and close (firing `close` on a later task).
 */
function loadRemoteHelpers({ fetchImpl, href = "http://127.0.0.1:7420/remote", dom = false, navigator: nav = {}, globals = {}, preset = {} } = {}) {
  const source = fs.readFileSync(path.join(HERE, "app.js"), "utf8");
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
    AbortSignal,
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
      getElementById: elementById,
      querySelector: () => noopEl(),
      querySelectorAll: () => [],
      createElement: () => noopEl(),
      createElementNS: () => noopEl(),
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
  vm.runInNewContext(source, sandbox, { filename: "web-remote/app.js" });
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
  const remote = loadRemoteHelpers({ fetchImpl, href: "http://127.0.0.1:7420/remote?url=https%3A%2F%2Fboxd.it%2Fabc1" });
  const intent = await remote.api.applyLocationIntent();
  assert.equal(intent.throwInput, "https://boxd.it/abc1");
  assert.deepEqual(remote.replacedUrls, ["/remote"]);
  assert.equal(remote.api.searchValue, "https://boxd.it/abc1");
  await new Promise((resolve) => setTimeout(resolve, 20));
  const resolve = calls.find((c) => c.url === "/api/v1/throw/resolve");
  assert.ok(resolve, "throw resolve was not called");
  assert.equal(resolve.init.method, "POST");
  assert.deepEqual(JSON.parse(resolve.init.body), { input: "https://boxd.it/abc1" });
  assert.equal(resolve.init.headers["Content-Type"], "application/json");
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

function jsonReply(status, body) {
  return { ok: status >= 200 && status < 300, status, headers: { get: () => "application/json" }, json: async () => body };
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
    calls.push({ path, method, body });
    const handler = routes[`${method} ${path.split("?")[0]}`];
    if (!handler) return jsonReply(404, { error: "not found" });
    const [status, reply] = handler(body, calls);
    return typeof reply === "string" ? textReply(status, reply) : jsonReply(status, reply);
  };
  const remote = loadRemoteHelpers({ fetchImpl, ...options });
  const video = remote.elementById("watch-video");
  Object.assign(video, { paused: true, currentTime: 0, duration: Number.NaN, plays: 0, pauses: 0 });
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
  const [, planned] = sent("/api/v1/plans");
  const [commit] = sent("/commit");
  assert.ok(planned.body.idempotency_key);
  assert.equal(commit.body.idempotency_key, planned.body.idempotency_key);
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
  remote.elementById("watch-stop").dispatch("click");
  await settle();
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

/** A MediaSource stand-in: each append adds one 2 s segment (the init segment adds none). */
function fakeMse() {
  const sources = [];
  class FakeSourceBuffer {
    mode = "segments";
    updating = false;
    appends = 0;
    listeners = new Map();
    get buffered() {
      const end = Math.max(0, this.appends - 1) * 2;
      return { length: end > 0 ? 1 : 0, start: () => 0, end: () => end };
    }
    addEventListener(type, handler) { this.listeners.set(type, handler); }
    removeEventListener(type) { this.listeners.delete(type); }
    appendBuffer() {
      this.appends += 1;
      setTimeout(() => this.listeners.get("updateend")?.(), 0);
    }
    remove() { setTimeout(() => this.listeners.get("updateend")?.(), 0); }
  }
  class MediaSource {
    static isTypeSupported() { return true; }
    readyState = "open";
    listeners = new Map();
    constructor() { sources.push(this); }
    addEventListener(type, handler) { this.listeners.set(type, handler); }
    open() { this.listeners.get("sourceopen")?.(); }
    addSourceBuffer() { return new FakeSourceBuffer(); }
    endOfStream() {}
  }
  class TestURL extends URL {
    static createObjectURL() { return "blob:velvet"; }
    static revokeObjectURL() {}
  }
  return { MediaSource, URL: TestURL, sources };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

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
  const { remote, sent } = watchRemote(routes, { preset: { "velvet.viewers": JSON.stringify(["Sam", "Robin"]) } });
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

test("an event session: the paused feeder stops polling, the Night mix restarts at the viewer, and a long pause resumes there", async () => {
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

  // Night mix: the brain restarts the event at the viewer's place; the offset maps it.
  video.currentTime = 30;
  remote.elementById("watch-audio").dispatch("click");
  await settle();
  const [audio] = sent("/audio");
  assert.deepEqual(audio.body, { night: true, position_secs: 4385 });
  assert.equal(remote.api.watchState.session.offset_secs, 4385);
  assert.equal(remote.api.watchState.pendingSeek, 0, "the new playlist starts at the viewer's place");
  video.dispatch("loadedmetadata");

  // A pause longer than the idle teardown: play goes through /resume at the title time.
  video.paused = true;
  video.currentTime = 12;
  remote.api.watchState.pausedAt = Date.now() - 61000;
  remote.elementById("watch-play").dispatch("click");
  await settle();
  const [resume] = sent("/resume");
  assert.deepEqual(resume.body, { position_secs: 4397 });
  assert.equal(remote.api.watchState.session.offset_secs, 4397);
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
  assert.equal(api.nightMixNote({ lane: "direct" }), "Night mix isn’t available in direct playback");
  assert.equal(api.nightMixNote({ lane: "remux" }), "Night mix isn’t available for this print");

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
  assert.equal(remote.elementById("watch-audio").getAttribute("aria-label"), "Audio: original. Night mix isn’t available in direct playback");
  remote.elementById("watch-audio").dispatch("click");
  assert.equal(remote.elementById("toast-text").textContent, "Night mix isn’t available in direct playback");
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

test("the watch-here styles: a quiet champagne, no card glow, the turned stage's insets, and dimming that never reaches the player", () => {
  const css = fs.readFileSync(path.join(HERE, "styles.css"), "utf8");
  assert.ok(css.includes('.app[data-here="true"] { --media-accent: rgba(216, 184, 120, 0.62) !important; }'));
  assert.match(css, /\.app\[data-here="true"\] \.now,\s*\.app\[data-here="true"\] \.now\[data-active="true"\] \{ border-color: transparent; box-shadow: none; \}/);
  assert.match(css, /\.app\[data-here="true"\] #watch-scrub::-webkit-slider-thumb \{ box-shadow: 0 0 0 3px rgb\(216 184 120 \/ 0\.16\); \}/);
  assert.ok(css.includes("html.watch-rotated, body.watch-rotated { overflow: hidden; }"));
  assert.match(css, /\.watch\[data-rotate="90"\] \.watch-upright \{\s*top: calc\(env\(safe-area-inset-right, 0px\) \+ 10px\);\s*right: calc\(env\(safe-area-inset-bottom, 0px\) \+ 10px\);/);
  assert.match(css, /\.watch\[data-rotate="270"\] \.watch-upright \{\s*top: calc\(env\(safe-area-inset-left, 0px\) \+ 10px\);\s*right: calc\(env\(safe-area-inset-top, 0px\) \+ 10px\);/);
  // Dimming for a sleeping TV is scoped to the TV's controls; the phone's own player stays lit.
  const dims = [...css.matchAll(/\.app\[data-ready="false"\] ([^,{]+)/g)].map((m) => m[1].trim());
  assert.deepEqual(dims, [".dpad", ".cluster", "#now-live .transport", "#now-live .scrub", "#now-live .now-next", ".dpad"]);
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

test("connectionChips keep the brain's order, drop thin or unknown nodes, and cap at four", () => {
  const { api } = loadRemoteHelpers();
  const chips = plain(api.connectionChips([
    VILLENEUVE,
    { role: "scored_by", kind: "person", id: "tmdb:person:947", name: "Hans Zimmer", titles: 9 },
    { role: "shot_by", kind: "person", id: "tmdb:person:1", name: "One-Off", titles: 1 },
    { role: "produced_by", kind: "studio", id: "tmdb:company:923", name: "Legendary", titles: 14 },
    VILLENEUVE,
    { role: "in_collection", kind: "collection", id: "tmdb:collection:726871", name: "Dune Collection", titles: 2 },
    { role: "directed_by", kind: "work", id: "movie:1", name: "Not a node", titles: 5 },
    { role: "created_by", kind: "person", id: "tmdb:person:2", name: "Fifth", titles: 3 },
  ]));
  assert.deepEqual(chips.map((c) => c.name), ["Denis Villeneuve", "Hans Zimmer", "Legendary", "Dune Collection"]);
  assert.deepEqual(chips.map((c) => c.caption), ["DIRECTED BY", "MUSIC BY", "STUDIO", "PART OF"]);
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
  remote.api.openConnection(conn, { siblings: [conn, zimmer], origin: { mediaId: "movie:693134", kind: "movie", ids: null } });
  await w3aSettle();
  assert.equal(calls[0], "/api/v1/connections/person/tmdb%3Aperson%3A137427?role=directed_by&local=1");
  assert.equal(calls[1], "/api/v1/connections/person/tmdb%3Aperson%3A137427?role=directed_by");
  const view = plain(remote.api.wallView);
  assert.equal(view.name, "Denis Villeneuve");
  // Newest first, as the brain sent it; the local paint does not pin Arrival to the top.
  assert.deepEqual(view.ids, ["movie:693134", "movie:329865", "movie:335984"]);
  assert.deepEqual(view.siblings, ["Hans Zimmer"]);
  assert.equal(remote.elementById("connection-summary").textContent, "3 films · 1 watched");
  assert.equal(remote.elementById("connection-role").textContent, "DIRECTOR");
});

const villeneuveWall = ({ fullDelayMs = 0 } = {}) => (url) => {
  const u = String(url);
  if (u.startsWith("/api/v1/connections/") && u.includes("local=1")) {
    return w3aJsonReply({ ...VILLENEUVE, items: [{ id: "movie:329865", kind: "movie", title: "Arrival" }], summary: "1 film" });
  }
  if (u.startsWith("/api/v1/connections/")) {
    return w3aJsonReply({
      ...VILLENEUVE,
      items: [
        { id: "movie:693134", kind: "movie", title: "Dune: Part Two" },
        { id: "movie:329865", kind: "movie", title: "Arrival" },
        { id: "movie:335984", kind: "movie", title: "Blade Runner 2049" },
      ],
      summary: "3 films",
    }, { delayMs: fullDelayMs });
  }
  if (u.endsWith("/connections")) return w3aJsonReply([VILLENEUVE]);
  return w3aJsonReply({ id: "movie:335984", kind: "movie", title: "Blade Runner 2049" });
};

test("the canonical reorder reuses painted tiles and keeps scroll and keyboard focus", async () => {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: villeneuveWall({ fullDelayMs: 60 }) });
  const [conn] = plain(remote.api.connectionChips([VILLENEUVE]));
  remote.api.openConnection(conn);
  await w3aSettle(30);
  const grid = remote.elementById("connection-grid");
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:329865"]);
  const arrival = grid.children[0];
  const arrivalButton = arrival.children[0];
  arrivalButton.focus();
  const body = remote.elementById("connection-sheet").querySelector(".sheet-body");
  body.scrollTop = 240;
  await w3aSettle(100);
  assert.deepEqual(grid.children.map((li) => li.dataset.id), ["movie:693134", "movie:329865", "movie:335984"]);
  assert.equal(grid.children[1], arrival, "the painted Arrival tile is moved, not rebuilt");
  assert.equal(body.scrollTop, 240);
  assert.equal(remote.focused(), arrivalButton, "keyboard focus survives the reorder");
});

test("a keyboard sibling swap keeps focus on the slot, which now holds the wall you left", async () => {
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: villeneuveWall() });
  const zimmer = { role: "scored_by", kind: "person", id: "tmdb:person:947", name: "Hans Zimmer", titles: 9 };
  const [conn, zim] = plain(remote.api.connectionChips([VILLENEUVE, zimmer]));
  remote.api.openConnection(conn, { siblings: [conn, zim] });
  const row = remote.elementById("connection-siblings");
  assert.equal(row.children.length, 1);
  row.children[0].focus();
  row.children[0].dispatch("click");
  assert.equal(plain(remote.api.wallView).name, "Hans Zimmer");
  assert.equal(row.children.length, 1);
  assert.match(row.children[0].getAttribute("aria-label"), /Denis Villeneuve/);
  assert.ok(row.contains(remote.focused()), "focus stays in the sibling row");
  assert.equal(remote.focused(), row.children[0]);
});

test("a Connection Sheet poster opens Title Detail, and its crew chip hops back to a wall", async () => {
  const calls = [];
  const wallFetch = villeneuveWall();
  const remote = loadRemoteHelpers({ dom: true, fetchImpl: (url) => { calls.push(String(url)); return wallFetch(url); } });
  const [conn] = plain(remote.api.connectionChips([VILLENEUVE]));
  remote.api.openConnection(conn);
  await w3aSettle(40);
  const wallSheet = remote.elementById("connection-sheet");
  const titleSheet = remote.elementById("title-sheet");
  const grid = remote.elementById("connection-grid");
  const blade = grid.children.find((li) => li.dataset.id === "movie:335984");
  blade.children[0].dispatch("click");
  // Detail, not playback: the living room keeps playing.
  assert.equal(titleSheet.open, true);
  assert.equal(wallSheet.open, true);
  await w3aSettle(40);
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
  assert.deepEqual(movies[0].chips.map((c) => c.label), ["10:30", "11:00", "11:30", "Midnight"]);
  assert.equal(movies[0].defaultChip, "lights:1380");
  // The Ends Before list folds into Tonight; the other time lenses stay in Lists.
  assert.deepEqual(movies[2].chips.map((c) => c.id), ["tonight:under95:movies", "list:movie:top_rated"]);
  assert.equal(plain(api.shelfGroupsFor("movies", cats, { lightsOut: 1440 }))[0].defaultChip, "lights:1440");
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
