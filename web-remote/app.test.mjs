import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");

function loadRemoteHelpers({ fetchImpl, href = "http://127.0.0.1:7420/remote" } = {}) {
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
      location: locationObj,
      history: historyObj,
    },
    location: locationObj,
    history: historyObj,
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
  return { api: exported, storage, elementById, replacedUrls, get socket() { return socket; } };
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

test("playback failures show TorBox's limit on the phone for the selected TV", async () => {
  const remote = loadRemoteHelpers();
  const { api } = remote;
  await api.connect();
  const { device } = skipFixture();
  reportPlayback(remote, device, null);
  remote.socket.receive({ type: "playback_failed", device_id: "another-tv", code: "TORBOX_MONTHLY_LIMIT" });
  const toast = remote.elementById("toast");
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
