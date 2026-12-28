// Addon fallback policy, brain error details and the play timeout (docs/AIOSTREAMS.md, sections 2 and 6).
// Needs no Wasm core: run with `node --test client-tv/webos/tests/playback-fallback.test.mjs`.
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const shellDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../web-shell");
const { BrainClient } = require(path.join(shellDir, "js/brain.js"));
require(path.join(shellDir, "js/source-rollback.js"));
const { pruneFallbackQueue, formatPlayError, settleFailedPlay, pickAutoPlayCandidates } = require(
  path.join(shellDir, "js/app.js"),
);

const cand = (id, provider) => (provider === undefined ? { id } : { id, provider });
// Three more sources from `aio` interleaved with two from `torz`.
const queue = () => [cand("aio:2", "aio"), cand("torz:1", "torz"), cand("aio:3", "aio"), cand("torz:2", "torz"), cand("aio:4", "aio")];
const ids = (list) => list.map((c) => c.id);
const ALL = ["aio:2", "torz:1", "aio:3", "torz:2", "aio:4"];

// Ticketed addon links in automatic play (docs/AIOSTREAMS.md, section 8).
test("automatic play needs a cached, ranked top pick and skips ineligible backups", () => {
  const addon = (n, cached) => ({ id: `aio:play:${String(n).repeat(32)}`, provider: "aio", score: 10, cached });
  const top = { id: "torz:aaaa", info_hash: "aaaa", cached: true, score: 12 };
  const ready = addon(1, true);
  const manual = [
    addon(2, false), addon(3), addon(4, "true"),
    { ...addon(5, true), score: 0 }, { ...addon(6, true), veto: 1 },
    { ...addon(7, true), veto_line: "Unsupported codec" },
    { id: "torz:bbbb", cached: false, score: 9 },
  ];
  const candidates = [top, ...manual, ready, ready, addon(8, true)];
  for (const auto_play of [undefined, ...manual]) {
    assert.deepEqual(pickAutoPlayCandidates({ auto_play, candidates }), []);
  }
  assert.deepEqual(ids(pickAutoPlayCandidates({ auto_play: top, candidates })),
    [top.id, ready.id, addon(8, true).id]);
});

test("profile source matching filters automatic backups by original index without relaxing eligibility", () => {
  const ready = id => ({ id, cached: true, score: 9 });
  const top = ready("primary");
  const candidates = [ready("first"), top, ready("excluded"), { ...ready("manual"), cached: false },
    { ...ready("vetoed"), veto: 1 }, { ...ready("zero"), score: 0 }, ready("last")];
  const resolve = { auto_play: top, candidates };
  const picks = auto_fallback_indices => ids(pickAutoPlayCandidates({ ...resolve, auto_fallback_indices }));
  assert.deepEqual(ids(pickAutoPlayCandidates(resolve)), ["primary", "first", "excluded", "last"]);
  assert.deepEqual(picks([6, 5, 4, 3, 1, 0, 0]), ["primary", "first", "last"]);
  assert.deepEqual(picks([6]), ["primary", "last"]);
  assert.deepEqual(picks([]), ["primary"]);
  for (const malformed of [null, false, "0", {}, [0, "6"], [6, -1], [0, 7], [6, 1.5], [0, null]]) {
    assert.deepEqual(picks(malformed), ["primary"]);
  }
  assert.deepEqual(pickAutoPlayCandidates({ candidates, auto_fallback_indices: [0] }), []);
});

test("skip codes drop every queued source from the failed provider and keep the others", () => {
  for (const code of ["ADDON_RATE_LIMITED", "ADDON_RETRY_PAUSED", "ADDON_ACCOUNT", "ADDON_BASE_URL_MISMATCH", "PLAYBACK_EXPIRED"]) {
    assert.deepEqual(ids(pruneFallbackQueue(code, cand("aio:1", "aio"), queue(), Object.create(null))), ["torz:1", "torz:2"], code);
  }
});

test("one-more codes allow a single further source from the failed provider", () => {
  for (const code of ["ADDON_NOT_READY", "ADDON_SOURCE_GONE", "ADDON_STREAM_UNSUPPORTED", "ADDON_P2P_REFUSED", "ADDON_PLAYBACK_FAILED"]) {
    const retried = Object.create(null);
    const afterFirst = pruneFallbackQueue(code, cand("aio:1", "aio"), queue(), retried);
    assert.deepEqual(ids(afterFirst), ["aio:2", "torz:1", "torz:2"], code);
    // The kept retry fails the same way: nothing more from that provider.
    const afterRetry = pruneFallbackQueue(code, afterFirst[0], afterFirst.slice(1), retried);
    assert.deepEqual(ids(afterRetry), ["torz:1", "torz:2"], code);
  }
  // Each provider has its own allowance.
  const retried = Object.create(null);
  const narrowed = pruneFallbackQueue("ADDON_SOURCE_GONE", cand("aio:1", "aio"), queue(), retried);
  assert.deepEqual(ids(pruneFallbackQueue("ADDON_NOT_READY", cand("torz:0", "torz"), narrowed, retried)), ["aio:2", "torz:1"]);
});

test("stop codes empty the queue", () => {
  for (const code of ["ADDON_PLAYBACK_BUSY", "PIN_CONFLICT"]) {
    assert.deepEqual(pruneFallbackQueue(code, cand("aio:1", "aio"), queue(), Object.create(null)), [], code);
    assert.deepEqual(pruneFallbackQueue(code, cand("x"), queue(), Object.create(null)), [], code);
  }
});

test("an older brain's errors leave the queue in today's order", () => {
  for (const code of [undefined, null, "", "TORBOX_MONTHLY_LIMIT", "ADDON_NOT_FOUND", "SOMETHING_NEW", "toString", "__proto__"]) {
    const retried = Object.create(null);
    assert.deepEqual(ids(pruneFallbackQueue(code, cand("aio:1", "aio"), queue(), retried)), ALL, String(code));
    assert.deepEqual(Object.keys(retried), []);
  }
  // A candidate with no provider cannot be grouped.
  assert.deepEqual(ids(pruneFallbackQueue("ADDON_RATE_LIMITED", cand("x"), queue(), Object.create(null))), ALL);
  assert.deepEqual(ids(pruneFallbackQueue("ADDON_SOURCE_GONE", cand("x", "  "), queue(), Object.create(null))), ALL);
});

test("an exhausted queue shows the brain's message and hint, and stops only a dead video", () => {
  assert.equal(
    formatPlayError({ status: 429, code: "ADDON_RATE_LIMITED", serverMessage: "The addon or its provider hit a limit.", hint: "Try again later." }),
    "The addon or its provider hit a limit. Try again later.",
  );
  assert.equal(formatPlayError({ status: 502, serverMessage: "The addon couldn't play this." }), "The addon couldn't play this.");
  assert.equal(formatPlayError(new Error("HTTP 500")), "Could not start stream");
  assert.equal(formatPlayError(null), "Could not start stream");

  const player = (error) => ({
    active: true,
    video: { error },
    stops: [],
    stop(alreadyReported) { this.stops.push(alreadyReported); this.active = false; },
  });
  const dead = player({ code: 2 });
  assert.equal(settleFailedPlay(dead, { serverMessage: "This source is missing or incomplete. Pick another." }),
    "This source is missing or incomplete. Pick another.");
  assert.deepEqual(dead.stops, [false]);
  const healthy = player(null);
  settleFailedPlay(healthy, null);
  assert.deepEqual(healthy.stops, []);
  settleFailedPlay(null, null);
});

function withFetch(fetchImpl, fn) {
  const prevFetch = globalThis.fetch;
  const prevStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const store = new Map();
  Object.defineProperty(globalThis, "localStorage", {
    value: { getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) },
    configurable: true,
    writable: true,
  });
  globalThis.fetch = fetchImpl;
  const client = new BrainClient();
  client.baseUrl = "http://brain.test:7420";
  return Promise.resolve()
    .then(() => fn(client))
    .finally(() => {
      globalThis.fetch = prevFetch;
      if (prevStorage) Object.defineProperty(globalThis, "localStorage", prevStorage);
      else delete globalThis.localStorage;
    });
}

const response = (status, body) => ({ ok: status >= 200 && status < 300, status, text: () => Promise.resolve(body) });

test("a failed brain request carries code, message and hint, and keeps status and message", () =>
  withFetch(
    () => Promise.resolve(response(429, JSON.stringify({
      code: "ADDON_RETRY_PAUSED",
      error: "This addon just failed twice for this title.\n​Velvet paused retries for a few minutes.",
      hint: "Pick a source from another addon.",
    }))),
    async (client) => {
      const err = await client.playStream({ media_id: "movie:1" }).then(() => null, (e) => e);
      assert.equal(err.status, 429);
      assert.equal(err.message, "HTTP 429");
      assert.equal(err.code, "ADDON_RETRY_PAUSED");
      assert.equal(err.serverMessage, "This addon just failed twice for this title. Velvet paused retries for a few minutes.");
      assert.equal(err.hint, "Pick a source from another addon.");
    },
  ));

test("a failed request with no usable JSON keeps today's error", () =>
  withFetch(
    (url) => Promise.resolve(response(502, url.endsWith("/home") ? "<html>bad gateway</html>" : JSON.stringify({ code: "bad code!", error: 7 }))),
    async (client) => {
      for (const p of [client.requestRaw("/api/v1/home"), client.playStream({ media_id: "movie:1" })]) {
        const err = await p.then(() => null, (e) => e);
        assert.equal(err.status, 502);
        assert.equal(err.message, "HTTP 502");
        assert.equal(err.code, undefined);
        assert.equal(err.serverMessage, undefined);
        assert.equal(err.hint, undefined);
      }
    },
  ));

test("the play request gets a 50 s timeout that aborts the fetch", () =>
  withFetch(
    (_url, opts) => new Promise((_resolve, reject) => {
      opts.signal.addEventListener("abort", () => reject(new Error("aborted")));
    }),
    async (client) => {
      let seen = null;
      const realRequestRaw = client.requestRaw;
      client.requestRaw = function (p, opts) {
        seen = opts;
        return realRequestRaw.call(this, p, Object.assign({}, opts, { timeoutMs: 20 }));
      };
      const err = await client.playStream({ media_id: "movie:1" }).then(() => null, (e) => e);
      assert.equal(seen.timeoutMs, 50000);
      assert.equal(err.timeout, true);
      assert.equal(err.status, undefined);
    },
  ));

test("requests without a timeout are left alone", () =>
  withFetch(
    (_url, opts) => {
      assert.equal(opts.signal, undefined);
      return Promise.resolve(response(200, "{}"));
    },
    async (client) => {
      assert.equal(await client.requestRaw("/api/v1/home"), "{}");
    },
  ));

test("debrid fallback respects other suppliers and source-scoped misses", () => {
  const failed = { debrid_provider: "torbox" };
  const candidates = [failed, { debrid_provider: "premiumize" }, { provider: "addon" }];
  const error = { provider: "torbox", skipProvider: true, serverMessage: "Try again." };
  assert.deepEqual(pruneFallbackQueue("PROVIDER_TIMEOUT", failed, candidates, {}, error), candidates.slice(1));
  assert.deepEqual(pruneFallbackQueue("PROVIDER_TIMEOUT", failed, candidates, {}, { skipProvider: true }), candidates.slice(1));
  assert.deepEqual(pruneFallbackQueue("PROVIDER_TIMEOUT", failed, candidates, {}, { skipProvider: false }), candidates);
  assert.deepEqual(pruneFallbackQueue("SOURCE_UNCACHED", failed, candidates, {}, error), candidates);
  assert.equal(formatPlayError(error), "TorBox · Try again.");
});
