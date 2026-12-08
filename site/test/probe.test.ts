import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { normalizeEmail } from "../src/probe.ts";
import { createApp, ORIGIN, TURNSTILE_CLA_OK, TURNSTILE_NO_ACTION, TURNSTILE_PROBE_OK, type App, bodyOf } from "./helpers.ts";

const EMAIL = "viewer.one@example.org";

function vote(app: App, body: Record<string, unknown>, options: { ip?: string; origin?: string } = {}): Promise<Response> {
  return app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: options.origin ?? ORIGIN },
    body: JSON.stringify({ "cf-turnstile-response": TURNSTILE_PROBE_OK, ...body }),
    ip: options.ip,
  });
}

function votes(app: App) {
  return app.db.rows<{ feature_key: string; voter_hash: string; email: string | null; created_at: string }>(
    "SELECT feature_key, voter_hash, email, created_at FROM demand_votes ORDER BY feature_key, voter_hash",
  );
}

test("counts start at zero for exactly the four stored feature keys", async () => {
  const app = createApp();
  const response = await app.request("/api/probe/counts");
  assert.equal(response.status, 200);
  assert.deepEqual(await bodyOf(response), { counts: { tvos: 0, play_store: 0, media_adapters: 0, cloud_relay: 0 } });
});

test("a vote is counted once per visitor per track, however often it is sent", async () => {
  const app = createApp();
  for (let i = 0; i < 3; i++) {
    const response = await vote(app, { feature_key: "tvos" });
    assert.equal(response.status, 200);
    assert.deepEqual((await bodyOf(response)).counts, { tvos: 1, play_store: 0, media_adapters: 0, cloud_relay: 0 });
  }
  await vote(app, { feature_key: "tvos" }, { ip: "203.0.113.99" });
  await vote(app, { feature_key: "cloud_relay" }, { ip: "203.0.113.99" });
  const counts = (await bodyOf(app.request("/api/probe/counts"))).counts;
  assert.deepEqual(counts, { tvos: 2, play_store: 0, media_adapters: 0, cloud_relay: 1 });
  assert.equal(votes(app).length, 3);
});

test("several tracks can be marked in one request, and a mark can be withdrawn", async () => {
  const app = createApp();
  const marked = await bodyOf(vote(app, { feature_keys: ["tvos", "play_store", "tvos"] }));
  assert.deepEqual(marked.voted.sort(), ["play_store", "tvos"]);
  const withdrawn = await bodyOf(vote(app, { feature_key: "tvos", interested: "false" }));
  assert.deepEqual(withdrawn.voted, ["play_store"]);
  assert.equal(withdrawn.counts.tvos, 0);
});

test("unknown or malformed track keys are rejected and nothing is stored", async () => {
  const app = createApp();
  for (const body of [
    {},
    { feature_key: "" },
    { feature_key: "linux" },
    { feature_key: "TVOS" },
    { feature_key: "tvos'; DROP TABLE demand_votes;--" },
    { feature_keys: ["tvos", "nope"] },
    { feature_keys: ["tvos", "play_store", "media_adapters", "cloud_relay", "extra"] },
  ]) {
    const response = await vote(app, body);
    assert.equal(response.status, 400, JSON.stringify(body));
    assert.deepEqual(await bodyOf(response), { ok: false, error: "invalid_feature" });
  }
  assert.equal(votes(app).length, 0);
});

test("an optional email is stored for follow-up and never comes back out", async () => {
  const app = createApp();
  const response = await vote(app, { feature_key: "tvos", email: `  ${EMAIL} ` });
  const text = await response.text();
  assert.equal(response.status, 200);
  assert.ok(!text.includes(EMAIL) && !text.includes("example.org"), "the vote response does not echo the address");
  assert.deepEqual(Object.keys(JSON.parse(text)).sort(), ["counts", "ok", "voted"]);
  assert.equal(votes(app)[0]!.email, EMAIL);

  for (const path of ["/api/probe/counts", "/", "/cla", "/robots.txt", "/api/probe/vote"]) {
    const page = await (await app.request(path)).text();
    assert.ok(!page.includes(EMAIL), `${path} does not expose the address`);
    assert.ok(!page.includes("viewer.one"), `${path} does not expose the address`);
  }
  const counts = await bodyOf(app.request("/api/probe/counts"));
  assert.deepEqual(Object.keys(counts), ["counts"]);
  assert.ok(Object.values(counts.counts).every((value) => typeof value === "number"));
});

test("an email already on file survives a later vote without one", async () => {
  const app = createApp();
  await vote(app, { feature_key: "tvos", email: EMAIL });
  await vote(app, { feature_key: "tvos" });
  assert.equal(votes(app)[0]!.email, EMAIL);
  await vote(app, { feature_key: "tvos", interested: "false" });
  assert.equal(votes(app).length, 0, "withdrawing the mark deletes the address with it");
});

test("a malformed email is rejected rather than stored", async () => {
  const app = createApp();
  for (const email of ["not-an-email", "a@b", "two@@example.org", "x y@example.org", "<script>@example.org", `${"a".repeat(250)}@example.org`, "a@example.org\r\nBcc: x@example.org"]) {
    const response = await vote(app, { feature_key: "tvos", email });
    assert.equal(response.status, 400, email);
    assert.deepEqual(await bodyOf(response), { ok: false, error: "invalid_email" });
  }
  assert.equal(votes(app).length, 0);
  assert.equal(normalizeEmail(undefined), null);
  assert.equal(normalizeEmail("   "), null);
  assert.equal(normalizeEmail("ok@example.org"), "ok@example.org");
});

test("the visitor is stored as a keyed hash, never as an address", async () => {
  const app = createApp();
  await vote(app, { feature_key: "tvos" }, { ip: "198.51.100.23" });
  const [row] = votes(app);
  assert.match(row!.voter_hash, /^[0-9a-f]{64}$/);
  assert.ok(!JSON.stringify(votes(app)).includes("198.51.100.23"));
  // The hash depends on the secret salt, so it cannot be rebuilt from the address alone.
  const other = createApp({ IP_HASH_SALT: "a-different-salt-0123456789" });
  await vote(other, { feature_key: "tvos" }, { ip: "198.51.100.23" });
  assert.notEqual(votes(other)[0]!.voter_hash, row!.voter_hash);
});

test("with no salt configured, votes are refused rather than stored reversibly", async () => {
  const app = createApp({ IP_HASH_SALT: "", SESSION_SECRET: "" });
  const response = await vote(app, { feature_key: "tvos" });
  assert.equal(response.status, 503);
  assert.equal(votes(app).length, 0);
});

test("Turnstile is enforced on votes whenever its secret is configured", async () => {
  const app = createApp();
  const bad = await vote(app, { feature_key: "tvos", "cf-turnstile-response": "wrong" });
  assert.equal(bad.status, 403);
  assert.deepEqual(await bodyOf(bad), { ok: false, error: "turnstile" });
  const missing = await vote(app, { feature_key: "tvos", "cf-turnstile-response": "" });
  assert.equal(missing.status, 403);
  // D5-11: a token minted for another action ("cla-sign") or without an action is rejected.
  const wrongAction = await vote(app, { feature_key: "tvos", "cf-turnstile-response": TURNSTILE_CLA_OK });
  assert.equal(wrongAction.status, 403);
  assert.deepEqual(await bodyOf(wrongAction), { ok: false, error: "turnstile" });
  const noAction = await vote(app, { feature_key: "tvos", "cf-turnstile-response": TURNSTILE_NO_ACTION });
  assert.equal(noAction.status, 403);
  assert.equal(votes(app).length, 0);

  const open = createApp({ TURNSTILE_SECRET_KEY: "" });
  assert.equal((await vote(open, { feature_key: "tvos", "cf-turnstile-response": "" })).status, 200);
  assert.equal(open.github.turnstileCalls.length, 0);
});

test("a cross-site vote is refused", async () => {
  const app = createApp();
  const response = await vote(app, { feature_key: "tvos" }, { origin: "https://evil.example" });
  assert.equal(response.status, 403);
  const navigational = await app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded", "Sec-Fetch-Site": "cross-site" },
    body: "feature_key=tvos",
  });
  assert.equal(navigational.status, 303);
  assert.equal(navigational.headers.get("Location"), "/?probe=error#roadmap");
  assert.equal(votes(app).length, 0);
});

test("the form works without JavaScript: a plain post redirects back to the roadmap", async () => {
  const app = createApp();
  const body = new URLSearchParams();
  body.append("feature_keys", "tvos");
  body.append("feature_keys", "media_adapters");
  body.append("email", EMAIL);
  body.append("cf-turnstile-response", TURNSTILE_PROBE_OK);
  const response = await app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded", Origin: ORIGIN },
    body: body.toString(),
  });
  assert.equal(response.status, 303);
  assert.equal(response.headers.get("Location"), "/?probe=thanks#roadmap");
  assert.deepEqual(votes(app).map((row) => row.feature_key), ["media_adapters", "tvos"]);
  const home = await (await app.request("/?probe=thanks")).text();
  assert.ok(!home.includes(EMAIL));
});

test("an oversized or unparseable body is rejected", async () => {
  const app = createApp();
  const big = await app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: ORIGIN },
    body: JSON.stringify({ feature_key: "tvos", email: "x".repeat(20_000) }),
  });
  assert.equal(big.status, 400);
  const broken = await app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: ORIGIN },
    body: "{not json",
  });
  assert.equal(broken.status, 400);
  assert.equal(votes(app).length, 0);
});

test("D5-08: site.js serializes probeToken on rapid checkbox clicks and handles Turnstile expiry/timeout callbacks", async () => {
  const siteJs = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../public/assets/site.js"), "utf8");

  interface FakeNode {
    checked?: boolean;
    value?: string;
    hidden?: boolean;
    textContent: string;
    clientWidth?: number;
    attrs: Map<string, string>;
    listeners: Map<string, ((event?: unknown) => void)[]>;
    getAttribute(name: string): string | null;
    setAttribute(name: string, value: string): void;
    removeAttribute(name: string): void;
    hasAttribute(name: string): boolean;
    addEventListener(type: string, fn: (event?: unknown) => void): void;
    dispatch(type: string, event?: unknown): void;
    querySelector(sel: string): FakeNode | null;
    querySelectorAll(sel: string): FakeNode[];
    classList: { add(): void; remove(): void };
    action?: string;
  }

  function makeNode(extra: Partial<FakeNode> = {}): FakeNode {
    const attrs = new Map<string, string>();
    const listeners = new Map<string, ((event?: unknown) => void)[]>();
    return {
      textContent: "",
      attrs,
      listeners,
      getAttribute(name) { return attrs.get(name) ?? null; },
      setAttribute(name, value) { attrs.set(name, String(value)); },
      removeAttribute(name) { attrs.delete(name); },
      hasAttribute(name) { return attrs.has(name); },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type)!.push(fn);
      },
      dispatch(type, event = {}) {
        for (const fn of listeners.get(type) || []) fn(event);
      },
      querySelector() { return null; },
      querySelectorAll() { return []; },
      classList: { add() {}, remove() {} },
      ...extra,
    };
  }

  const slot = makeNode({ clientWidth: 320 });
  const status = makeNode();
  const box1 = makeNode({ value: "tvos", checked: false });
  const box2 = makeNode({ value: "webos", checked: false });
  const form = makeNode({
    action: "/api/probe/vote",
    querySelector(sel) {
      if (sel === "[data-turnstile-slot]") return slot;
      if (sel === "[data-probe-status]") return status;
      return null;
    },
    querySelectorAll(sel) {
      if (sel === 'input[name="feature_keys"]') return [box1, box2];
      return [];
    },
  });
  form.setAttribute("data-sitekey", "site-key-1");

  const claSlot = makeNode({ clientWidth: 320 });
  const claForm = makeNode({
    querySelector(sel) {
      if (sel === "[data-turnstile-slot]") return claSlot;
      return null;
    },
  });
  claForm.setAttribute("data-sitekey", "site-key-1");

  const renders: Record<string, unknown>[] = [];
  const executions: number[] = [];
  const resets: number[] = [];
  const fetchBodies: Record<string, unknown>[] = [];
  const domLoaded: (() => void)[] = [];
  const sandbox: Record<string, unknown> = {
    Promise,
    Date,
    Object,
    Array,
    Number,
    String,
    Boolean,
    Error,
    JSON,
    URL,
    URLSearchParams,
    setTimeout,
    clearTimeout,
    fetch: async (_url: string, init: { body: string }) => {
      const parsed = JSON.parse(init.body) as Record<string, unknown>;
      fetchBodies.push(parsed);
      return {
        ok: true,
        json: async () => ({ ok: true, counts: {}, voted: [parsed.feature_key] }),
      };
    },
    document: {
      documentElement: makeNode(),
      readyState: "complete",
      addEventListener(type: string, fn: () => void) {
        if (type === "DOMContentLoaded") domLoaded.push(fn);
      },
      getElementById() { return null; },
      querySelector() { return null; },
      querySelectorAll(sel: string) {
        if (sel === "[data-probe]") return [form];
        if (sel === "[data-sign]") return [claForm];
        return [];
      },
    },
    navigator: {},
  };
  const win = {
    location: { pathname: "/", hash: "", search: "" },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    setTimeout,
    clearTimeout,
    addEventListener() {},
    turnstile: {
      render(_el: unknown, opts: Record<string, unknown>) {
        renders.push(opts);
        return renders.length;
      },
      execute(id: number) { executions.push(id); },
      reset(id: number) { resets.push(id); },
    },
  };
  sandbox.window = win;
  sandbox.globalThis = sandbox;
  vm.runInNewContext(siteJs, sandbox, { filename: "site/public/assets/site.js" });
  for (const fn of domLoaded) fn();

  // CLA widget registers expired-callback and timeout-callback that reset the widget.
  const claRender = renders.find((r) => r.action === "cla-sign")!;
  assert.equal(typeof claRender["expired-callback"], "function");
  assert.equal(typeof claRender["timeout-callback"], "function");
  (claRender["expired-callback"] as () => void)();
  (claRender["timeout-callback"] as () => void)();
  assert.equal(resets.length, 2);

  // Rapid multi-checkbox clicks serialize probeToken so box2 waits for box1 instead of stranding it.
  box1.checked = true;
  box1.dispatch("change");
  box2.checked = true;
  box2.dispatch("change");
  await new Promise((r) => setTimeout(r, 10));

  const probeRender = renders.find((r) => r.action === "probe")!;
  assert.equal(probeRender.action, "probe");
  assert.equal(typeof probeRender["expired-callback"], "function");
  assert.equal(typeof probeRender["timeout-callback"], "function");
  assert.equal(executions.length, 1, "second click must wait in queue until first Turnstile execution finishes");

  // Complete click 1 -> click 2 starts automatically.
  (probeRender.callback as (token: string) => void)("tok-1");
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(executions.length, 2, "second click executes once first settles");
  assert.equal(fetchBodies.length, 1);
  assert.equal(fetchBodies[0]!["cf-turnstile-response"], "tok-1");

  // Expire/timeout on click 2 resolves cleanly (empty token) instead of hanging forever.
  (probeRender["timeout-callback"] as () => void)();
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(fetchBodies.length, 2);
  assert.equal(fetchBodies[1]!["cf-turnstile-response"], undefined);

  // If turnstile.render returns undefined on a fresh form, probeToken resolves "" without stalling the queue.
  const badSlot = makeNode({ clientWidth: 320 });
  const badBox = makeNode({ value: "tvos", checked: false });
  const badForm = makeNode({
    action: "/api/probe/vote",
    querySelector(sel) { return sel === "[data-turnstile-slot]" ? badSlot : null; },
    querySelectorAll(sel) { return sel === 'input[name="feature_keys"]' ? [badBox] : []; },
  });
  badForm.setAttribute("data-sitekey", "site-key-1");
  const badDomLoaded: (() => void)[] = [];
  const badFetches: unknown[] = [];
  const badSandbox: Record<string, unknown> = {
    Promise, Date, Object, Array, Number, String, Boolean, Error, JSON, URL, URLSearchParams, setTimeout, clearTimeout,
    fetch: async (_u: string, init: { body: string }) => {
      badFetches.push(JSON.parse(init.body));
      return { ok: true, json: async () => ({ ok: true, counts: {}, voted: ["tvos"] }) };
    },
    document: {
      documentElement: makeNode(),
      addEventListener(type: string, fn: () => void) { if (type === "DOMContentLoaded") badDomLoaded.push(fn); },
      getElementById() { return null; },
      querySelector() { return null; },
      querySelectorAll(sel: string) { return sel === "[data-probe]" ? [badForm] : []; },
    },
    navigator: {},
  };
  badSandbox.window = {
    location: { pathname: "/", hash: "", search: "" },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    setTimeout, clearTimeout, addEventListener() {},
    turnstile: { render() { return undefined; }, execute() { throw new Error("should not execute undefined widget"); }, reset() {} },
  };
  badSandbox.globalThis = badSandbox;
  vm.runInNewContext(siteJs, badSandbox, { filename: "site/public/assets/site.js" });
  for (const fn of badDomLoaded) fn();
  badBox.checked = true;
  badBox.dispatch("change");
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(badFetches.length, 1, "undefined widget must resolve '' instead of stalling probe queue");
});
