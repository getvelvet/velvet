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
  const noopEl = () => ({
    addEventListener() {},
    setAttribute() {},
    getAttribute() { return null; },
    removeAttribute() {},
    classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
    children: [],
    style: {},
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
  });
  let exported = null;
  const storage = new Map();
  const sandbox = {
    URL,
    URLSearchParams,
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
      getElementById: () => noopEl(),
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
      location: { pathname: "/remote", search: "", hash: "", origin: "http://127.0.0.1:7420", protocol: "http:", host: "127.0.0.1:7420" },
      history: { replaceState() {} },
    },
    location: { pathname: "/remote", search: "", hash: "", origin: "http://127.0.0.1:7420", protocol: "http:", host: "127.0.0.1:7420" },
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
  return { api: exported, storage };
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
  const byType = new Map(events.map((e) => [e.type, e]));
  assert.equal(byType.get("dpad").action, "long_select");
  assert.equal(byType.get("playback_control").action, "seek");
  assert.equal(byType.get("device_state").now_playing.media_id, "movie:693134");
  assert.equal(byType.get("device_state").telemetry.audio_output, "optical_spdif");
  assert.equal(byType.get("device_list").devices[0].device_id, "tv-1");

  const pairing = JSON.parse(
    fs.readFileSync(path.join(ROOT, "testdata/contract/pairing.json"), "utf8"),
  );
  assert.match(pairing.pair_code, /^\d{6}$/);
  assert.ok(pairing.remote_url.endsWith("/remote"));
});
