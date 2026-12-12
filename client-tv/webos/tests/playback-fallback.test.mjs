// Brain error details and the play timeout (docs/AIOSTREAMS.md, sections 2 and 6).
// Needs no Wasm core: run with `node --test client-tv/webos/tests/playback-fallback.test.mjs`.
import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const webosDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const { BrainClient } = require(path.join(webosDir, "js/brain.js"));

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
