import assert from "node:assert/strict";
import { test } from "node:test";
import { normalizeEmail } from "../src/probe.ts";
import { createApp, ORIGIN, TURNSTILE_OK, type App, bodyOf } from "./helpers.ts";

const EMAIL = "viewer.one@example.org";

function vote(app: App, body: Record<string, unknown>, options: { ip?: string; origin?: string } = {}): Promise<Response> {
  return app.request("/api/probe/vote", {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: options.origin ?? ORIGIN },
    body: JSON.stringify({ "cf-turnstile-response": TURNSTILE_OK, ...body }),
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
  body.append("cf-turnstile-response", TURNSTILE_OK);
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
