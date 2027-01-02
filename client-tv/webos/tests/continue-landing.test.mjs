// The first Home opens the TV on the section watched last. The real core, shell and Brain adapters,
// over the shipped page's own elements.
import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import ABI from "../../web-shell/js/abi_layout.js";
import coreHost from "../../web-shell/js/core-host.js";

const read = file => fs.readFileSync(new URL(file, import.meta.url));
const wasm = ["../../web-shell/wasm/", "../../engine/zig-out/web/"].map(dir =>
  new URL(dir + "velvet_core.wasm", import.meta.url)).find(file => fs.existsSync(file));
if (!wasm) throw new Error("Missing velvet_core.wasm. Build it first with: (cd client-tv/engine && zig build wasm)");

const OLD = "2026-12-01T20:00:00Z", MID = "2026-12-20T20:00:00.123456789Z", NEW = "2026-12-31T20:00:00Z";
const BACK = 461;

function rail(section, id, kind, last_played) {
  const unit = kind === "movie" ? {} : { season: 1, episode: 2 };
  return { id: "continue-" + section, section, title: "Continue Watching", card_style: "landscape",
    items: last_played ? [{ id, kind, title: "Last in " + section, overview: "",
      backdrop_path: `/api/v1/artwork/backdrop/${section}.webp`,
      progress: { media_id: id, kind, title: section, ...unit, position_secs: 600, duration_secs: 1500, percent: 40, watched: false, last_played } }] : [] };
}
const home = (movies, tv, anime) => ({ brain_name: "Test", rails: [
  rail("movies", "movie:1", "movie", movies), rail("tv", "series:2", "series", tv), rail("anime", "al:3", "anime", anime)] });

function element() {
  const classes = new Set(), attributes = {};
  return {
    dataset: {}, style: {}, children: [], hidden: true, attributes,
    get className() { return [...classes].join(" "); },
    set className(value) { classes.clear(); value.split(" ").filter(Boolean).forEach(name => classes.add(name)); },
    classList: {
      add: name => classes.add(name), remove: name => classes.delete(name), contains: name => classes.has(name),
      toggle(name, on = !classes.has(name)) { if (on) classes.add(name); else classes.delete(name); },
    },
    get firstChild() { return this.children[0] ?? null; },
    querySelectorAll(selector) { return this.children.filter(child => child.classList.contains(selector.slice(1))); },
    querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; },
    getAttribute: name => attributes[name] ?? null,
    setAttribute(name, value) { attributes[name] = value; },
    removeAttribute(name) { delete attributes[name]; },
    appendChild(child) { child.parentElement = this; this.children.push(child); return child; },
    removeChild(child) { this.children.splice(this.children.indexOf(child), 1); },
    addEventListener() {}, focus() {}, blur() {}, load() {}, pause() {},
  };
}

async function tv(homes) {
  const elements = new Map([...read("../../web-shell/index.html").toString().matchAll(/\bid="([^"]+)"/g)].map(m => [m[1], element()]));
  const el = id => elements.get(id);
  const listeners = {}, storage = new Map(), frames = [];
  const document = { ...element(), body: element(), documentElement: element(), activeElement: null,
    createElement: element, createDocumentFragment: element, createTextNode: textContent => ({ textContent }),
    getElementById: id => el(id) ?? null, addEventListener(name, fn) { listeners[name] = fn; } };
  const context = vm.createContext({ VELVET_ABI: ABI, URL, URLSearchParams, document, window: element(), navigator: {},
    localStorage: { getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value), removeItem: key => storage.delete(key) },
    requestAnimationFrame: fn => frames.push(fn), setTimeout: () => 1, clearTimeout() {}, setInterval: () => 1, clearInterval() {} });
  for (const file of ["../js/platform.js", "../../web-shell/js/brain.js", "../../web-shell/js/player.js",
    "../../web-shell/js/source-rollback.js"]) vm.runInContext(read(file).toString(), context);
  let exits = 0;
  context.VelvetPlatform.exit = () => { exits += 1; };
  context.module = { exports: {} };
  vm.runInContext(read("../../web-shell/js/app.js").toString().replace("module.exports = {",
    "module.exports = { state, loadHome, loadViewer, bindInput, clearViewer, historyAction,"), context);
  const { state, loadHome, loadViewer, bindInput, clearViewer, historyAction } = context.module.exports;
  state.player = { active: false };
  const host = state.core = new coreHost.CoreHost(ABI, { nowUnix: () => 1798760000, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(read(wasm), 0);
  const brain = state.brain = new context.VelvetBrain.BrainClient();
  brain.connected = true;
  brain.verifiedBrainId = "brain-one";
  brain.setViewer("household");
  const feeds = [];
  brain.requestRaw = async path => {
    if (path === "/api/v1/home") return JSON.stringify(await homes[brain.viewer.id]);
    if (path.startsWith("/api/v1/feed")) feeds.push(path);
    return "{}";
  };
  elements.get("setup-overlay").hidden = true;
  bindInput();

  const draw = () => { for (let ms = 16; frames.length && ms < 4000; ms += 16) frames.shift()(ms); };
  const page = { el, host, brain, feeds, exits: () => exits,
    async load() { await loadHome(); draw(); },
    // A launch with this Home saved from the last one. Resolves to the wait for the live Home.
    launch(saved) {
      brain.saveCachedHome(JSON.stringify(saved));
      const live = loadViewer();
      draw();
      return { live: live.then(draw) };
    },
    async switchTo(id) {
      clearViewer();
      brain.setViewer(id);
      historyAction({ action: "profiles", ok: true, active_id: id, default_id: "household",
        profiles: [{ id: "household", name: "Everyone" }, { id: "profile:kid", name: "Kid", is_kids: true }] });
      await page.load();
    },
    back() { listeners.keydown({ keyCode: BACK, preventDefault() {} }); draw(); },
    shown: () => ({
      label: el("section-label").textContent,
      drawer: el("drawer-nav").children.filter(row => row.classList.contains("active")).map(row => row.textContent),
      tab: el("tab-bar").children.filter(row => row.classList.contains("active")).map(row => row.textContent),
      hero: el("hero-title").textContent,
      focused: Array.from(state.gridCards, card => card.classList.contains("focused")),
      backdrop: state.snapshots.chrome.backdrop,
    }),
  };
  return page;
}

const on = (label, section) => ({ label, drawer: [label], tab: ["Continue Watching"], hero: "Last in " + section,
  focused: [true], backdrop: `/api/v1/artwork/backdrop/${section}.webp` });

test("the first Home shows the section watched last: label, drawer, hero, backdrop and focused card", async () => {
  for (const [rails, label, section] of [
    [home(null, OLD, null), "TV Shows", "tv"],
    [home(OLD, MID, NEW), "Anime", "anime"],
    [home(OLD, MID, null), "TV Shows", "tv"],
    [home(NEW, MID, OLD), "Movies", "movies"],
  ]) {
    const page = await tv({ household: rails });
    await page.load();
    assert.deepEqual(page.shown(), on(label, section));
    assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.content_grid);
    assert.deepEqual(page.feeds, [], "Continue Watching needs no feed");
  }
});

test("nothing in progress keeps Movies, and a later Home does not move the viewer", async () => {
  const homes = { household: home(null, null, null) };
  const page = await tv(homes);
  await page.load();
  assert.equal(page.shown().label, "Movies");
  assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
  homes.household = home(null, NEW, null);
  await page.load();
  assert.equal(page.shown().label, "Movies");
});

test("a profile switch shows what the new viewer watched last", async () => {
  const page = await tv({ household: home(NEW, OLD, null), "profile:kid": home(null, OLD, NEW) });
  await page.load();
  assert.deepEqual(page.shown(), on("Movies", "movies"));
  await page.switchTo("profile:kid");
  assert.deepEqual(page.shown(), on("Anime", "anime"));
});

test("the saved offline Home keeps the dates the landing needs", async () => {
  const page = await tv({ household: home(OLD, MID, NEW) });
  await page.load();
  const dates = JSON.parse(page.brain.getCachedHome()).rails.map(r => r.items[0].progress.last_played);
  assert.deepEqual(dates, [OLD, MID, NEW]);
});

test("Back leaves the app from the section it opened on, and from Movies, but from no other", async () => {
  const page = await tv({ household: home(null, NEW, OLD) });
  await page.load();
  page.back(); // card to tabs
  assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
  assert.equal(page.exits(), 0);
  page.back();
  assert.equal(page.exits(), 1);

  const goTo = row => {
    page.host.dpad(ABI.DpadAction.back, false);
    for (let i = 0; i < 4; i++) page.host.dpad(ABI.DpadAction.up, false);
    for (let i = 0; i < row; i++) page.host.dpad(ABI.DpadAction.down, false);
    page.host.dpad(ABI.DpadAction.select, false);
    page.host.tick(1 / 60);
    assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
  };
  goTo(2);
  assert.equal(page.host.u32("section"), ABI.Section.anime);
  page.back();
  assert.equal(page.exits(), 1, "Anime opens the drawer");
  page.back(); // closes the drawer
  goTo(0);
  assert.equal(page.host.u32("section"), ABI.Section.movies);
  page.back();
  assert.equal(page.exits(), 2);
});

function later() {
  let arrive, fail;
  const promise = new Promise((resolve, reject) => { arrive = resolve; fail = reject; });
  return { promise, arrive, fail };
}

test("a launch opens from the saved Home, and the live one settles where", async () => {
  for (const [saved, first, live, settled] of [
    [home(OLD, null, null), on("Movies", "movies"), home(OLD, NEW, null), on("TV Shows", "tv")],
    [home(OLD, MID, null), on("TV Shows", "tv"), home(OLD, MID, NEW), on("Anime", "anime")],
    [home(OLD, MID, null), on("TV Shows", "tv"), home(NEW, MID, null), on("Movies", "movies")],
    [home(OLD, NEW, null), on("TV Shows", "tv"), home(OLD, null, null), on("Movies", "movies")],
    [home(null, null, null), null, home(null, OLD, NEW), on("Anime", "anime")],
  ]) {
    const answer = later(), homes = { household: answer.promise };
    const page = await tv(homes);
    const launch = page.launch(saved);
    if (first) assert.deepEqual(page.shown(), first);
    else assert.equal(page.shown().label, "Movies");
    answer.arrive(live);
    await launch.live;
    assert.deepEqual(page.shown(), settled);
    assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.content_grid);

    homes.household = home(NEW, NEW, NEW);
    await page.load();
    assert.equal(page.shown().label, settled.label, "only the first live Home may move the viewer");
  }
});

test("when the live Home has nothing left in progress, the launch ends on the Movies tabs", async () => {
  const answer = later();
  const page = await tv({ household: answer.promise });
  const launch = page.launch(home(null, NEW, null));
  assert.equal(page.shown().label, "TV Shows");
  answer.arrive(home(null, null, null));
  await launch.live;
  assert.equal(page.shown().label, "Movies");
  assert.deepEqual(page.shown().drawer, ["Movies"]);
  assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
  page.back();
  assert.equal(page.exits(), 1);
});

test("offline, the launch stays where the saved Home opened", async () => {
  const answer = later();
  const page = await tv({ household: answer.promise });
  const launch = page.launch(home(OLD, MID, NEW));
  answer.fail(new Error("offline"));
  await launch.live;
  assert.deepEqual(page.shown(), on("Anime", "anime"));
});

test("a viewer who used the remote on the saved Home is not moved by the live one", async () => {
  const answer = later();
  const page = await tv({ household: answer.promise });
  const launch = page.launch(home(OLD, MID, null));
  page.back(); // card to tabs
  assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
  answer.arrive(home(OLD, MID, NEW));
  await launch.live;
  assert.equal(page.shown().label, "TV Shows");
  assert.equal(page.host.u32("focus_zone"), ABI.FocusZone.top_tabs);
});
