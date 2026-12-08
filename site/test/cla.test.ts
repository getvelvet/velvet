import assert from "node:assert/strict";
import { test } from "node:test";
import { CLA_MARKDOWN, CLA_TEXT_SHA256 } from "../src/cla/text.ts";
import { signToken } from "../src/crypto.ts";
import { cookieHeader, cookiesFrom, createApp, csrfFrom, deliver, ORIGIN, pullEvent, SESSION_SECRET, sign, signIn, START, TURNSTILE_NO_ACTION, TURNSTILE_OK, TURNSTILE_PROBE_OK, user, bodyOf } from "./helpers.ts";

const ADA = user(1001, "ada");
const GRACE = user(1002, "grace");
const SHA_A = "a".repeat(40);
const SHA_B = "b".repeat(40);
const SHA_C = "c".repeat(40);

function signatures(app: ReturnType<typeof createApp>) {
  return app.db.rows<Record<string, unknown>>("SELECT * FROM cla_signatures ORDER BY github_user_id");
}

// ---- The page --------------------------------------------------------------------------------

test("GET /cla renders the agreement, including the AI responsibility clause", async () => {
  const app = createApp();
  const response = await app.request("/cla?pr=128");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Cache-Control"), "no-store");
  const html = await response.text();
  assert.match(html, /<h2>What you agree to<\/h2>/);
  assert.match(html, /<strong>AI- and agent-assisted code\.<\/strong>/);
  assert.match(html, /personally reviewed and verified the whole submission/);
  assert.match(html, /<strong>You keep your copyright\.<\/strong>/);
  assert.match(html, /href="\/api\/cla\/oauth\/start\?pr=128"/);
  assert.match(html, new RegExp(CLA_TEXT_SHA256.slice(0, 12)));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/docs/legal/CLA.md"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/.github/CONTRIBUTING.md"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/docs/legal/TRADEMARK.md"));
  assert.ok(!html.includes('name="csrf"'), "no form before sign-in");
});

test("the agreement text is the one whose hash versions every signature", async () => {
  const digest = Buffer.from(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(CLA_MARKDOWN))).toString("hex");
  assert.equal(digest, CLA_TEXT_SHA256);
});

test("GET /cla ignores a hostile pr or error parameter", async () => {
  const app = createApp();
  const html = await (await app.request('/cla?pr=1"><script>alert(1)</script>&error=<img src=x>')).text();
  assert.ok(!html.includes("<script>alert"));
  assert.ok(!html.includes("<img src=x>"));
  assert.match(html, /href="\/api\/cla\/oauth\/start"/);
});

test("signing stays closed until every credential is configured", async () => {
  for (const missing of ["SESSION_SECRET", "GITHUB_OAUTH_CLIENT_ID", "GITHUB_OAUTH_CLIENT_SECRET", "TURNSTILE_SECRET_KEY", "TURNSTILE_SITE_KEY"] as const) {
    const app = createApp({ [missing]: "" });
    assert.match(await (await app.request("/cla")).text(), /Signing opens soon\./, missing);
    const start = await app.request("/api/cla/oauth/start");
    assert.equal(start.headers.get("Location"), "/cla?error=config#sign", missing);
    const post = await app.request("/api/cla/sign", { method: "POST", headers: { Accept: "application/json", Origin: ORIGIN }, body: "" });
    assert.equal(post.status, 503, missing);
    assert.equal(signatures(app).length, 0);
  }
});

// ---- OAuth start -----------------------------------------------------------------------------

test("oauth start asks GitHub for read:user only via the dedicated OAuth App and sets a signed, locked-down state cookie", async () => {
  const app = createApp();
  const response = await app.request("/api/cla/oauth/start?pr=128");
  assert.equal(response.status, 302);
  const target = new URL(response.headers.get("Location")!);
  assert.equal(`${target.origin}${target.pathname}`, "https://github.com/login/oauth/authorize");
  assert.equal(target.searchParams.get("scope"), "read:user");
  assert.equal(target.searchParams.get("client_id"), "Ov23li.oauthclient");
  assert.notEqual(target.searchParams.get("client_id"), app.env.GITHUB_APP_ID);
  assert.equal(target.searchParams.get("redirect_uri"), "https://getvelvet.tv/api/cla/oauth/callback");
  const state = target.searchParams.get("state")!;
  assert.ok(state.length >= 43, "at least 256 bits of state");

  const cookie = cookiesFrom(response).get("__Host-velvet_cla_state")!;
  assert.match(cookie.attributes, /HttpOnly/);
  assert.match(cookie.attributes, /Secure/);
  assert.match(cookie.attributes, /SameSite=Lax/);
  assert.match(cookie.attributes, /Path=\//);
  assert.match(cookie.attributes, /Max-Age=600/);
  assert.ok(!/Domain=/i.test(cookie.attributes));
  const claims = JSON.parse(Buffer.from(cookie.value.split(".")[0]!, "base64url").toString());
  assert.equal(claims.nonce, state);
  assert.equal(claims.pr, 128);

  const again = await app.request("/api/cla/oauth/start?pr=128");
  assert.notEqual(new URL(again.headers.get("Location")!).searchParams.get("state"), state, "state is fresh per attempt");
});

test("oauth start accepts only a positive integer pr", async () => {
  const app = createApp();
  for (const bad of ["0", "-1", "abc", "1e3", "12;drop", "1.5", "%207", "7%20", "0x10", "99999999999", "", "%0d%0aSet-Cookie:x=1"]) {
    const response = await app.request(`/api/cla/oauth/start?pr=${bad}`);
    assert.equal(response.status, 400, `pr=${JSON.stringify(bad)}`);
    assert.equal(response.headers.getSetCookie().length, 0);
    assert.equal(response.headers.get("Location"), null);
  }
  assert.equal((await app.request("/api/cla/oauth/start?pr=42")).status, 302);
  assert.equal((await app.request("/api/cla/oauth/start")).status, 302);
});

// ---- OAuth callback --------------------------------------------------------------------------

test("oauth callback exchanges the code and sets a 15 minute session cookie", async () => {
  const app = createApp();
  const start = await app.request("/api/cla/oauth/start?pr=128");
  const state = new URL(start.headers.get("Location")!).searchParams.get("state")!;
  app.github.oauthCodes.set("good-code", "user-token");
  app.github.oauthUsers.set("user-token", ADA);
  const callback = await app.request(`/api/cla/oauth/callback?code=good-code&state=${state}`, {
    headers: { Cookie: cookieHeader(cookiesFrom(start)) },
  });
  assert.equal(callback.status, 302);
  assert.equal(callback.headers.get("Location"), "/cla?pr=128#sign");
  const jar = cookiesFrom(callback);
  assert.equal(jar.get("__Host-velvet_cla_state")!.value, "", "the state cookie is spent");
  const session = jar.get("__Host-velvet_cla_session")!;
  assert.match(session.attributes, /HttpOnly/);
  assert.match(session.attributes, /Secure/);
  assert.match(session.attributes, /SameSite=Lax/);
  assert.match(session.attributes, /Max-Age=900/);
  const claims = JSON.parse(Buffer.from(session.value.split(".")[0]!, "base64url").toString());
  assert.equal(claims.id, 1001);
  assert.equal(claims.login, "ada");
  assert.equal(claims.exp, Math.floor(START / 1000) + 900);
  assert.ok(!session.value.includes("user-token"), "the GitHub token is not kept");

  const page = await (await app.request("/cla?pr=128", { headers: { Cookie: cookieHeader(jar) } })).text();
  assert.match(page, /Signed in as @ada/);
  assert.match(page, /name="csrf" value="[0-9a-f]{64}"/);
});

test("oauth callback rejects a missing, mismatched, forged, expired, or wrong-purpose state", async () => {
  const app = createApp();
  app.github.oauthCodes.set("good-code", "user-token");
  app.github.oauthUsers.set("user-token", ADA);
  const start = await app.request("/api/cla/oauth/start?pr=128");
  const state = new URL(start.headers.get("Location")!).searchParams.get("state")!;
  const stateCookie = cookiesFrom(start).get("__Host-velvet_cla_state")!.value;
  const [payload, mac] = stateCookie.split(".") as [string, string];

  const forgedPayload = Buffer.from(JSON.stringify({ ...JSON.parse(Buffer.from(payload, "base64url").toString()), pr: 999 })).toString("base64url");
  const attackerSigned = await signToken("attacker-secret", { typ: "cla-state", exp: Math.floor(START / 1000) + 600, nonce: state, pr: 128 });
  const sessionAsState = await signToken(SESSION_SECRET, { typ: "cla-session", exp: Math.floor(START / 1000) + 600, nonce: state, pr: 128 });

  const cases: [string, string, string | null][] = [
    ["no cookie (login CSRF)", state, null],
    ["state from another browser", "x".repeat(43), stateCookie],
    ["empty state", "", stateCookie],
    ["payload edited, old signature", state, `${forgedPayload}.${mac}`],
    ["signature truncated", state, `${payload}.${mac.slice(0, -4)}`],
    ["signed with another key", state, attackerSigned],
    ["session token replayed as state", state, sessionAsState],
    ["garbage", state, "not-a-token"],
  ];
  for (const [label, query, cookie] of cases) {
    const response = await app.request(`/api/cla/oauth/callback?code=good-code&state=${query}`, {
      headers: cookie === null ? {} : { Cookie: `__Host-velvet_cla_state=${cookie}` },
    });
    assert.equal(response.headers.get("Location"), "/cla?error=state#sign", label);
    assert.ok(!cookiesFrom(response).get("__Host-velvet_cla_session")?.value, `${label}: no session`);
  }
  assert.equal(app.github.callsTo("POST", /oauth\/access_token/).length, 0, "the code is never exchanged on a bad state");

  app.clock.now = START + 601_000;
  const expired = await app.request(`/api/cla/oauth/callback?code=good-code&state=${state}`, { headers: { Cookie: `__Host-velvet_cla_state=${stateCookie}` } });
  assert.equal(expired.headers.get("Location"), "/cla?error=state#sign", "state older than 10 minutes");
});

test("oauth callback handles a cancelled or failed GitHub sign-in without a session", async () => {
  const app = createApp();
  const start = await app.request("/api/cla/oauth/start?pr=128");
  const state = new URL(start.headers.get("Location")!).searchParams.get("state")!;
  const cookie = cookieHeader(cookiesFrom(start));

  const denied = await app.request(`/api/cla/oauth/callback?error=access_denied&state=${state}`, { headers: { Cookie: cookie } });
  assert.equal(denied.headers.get("Location"), "/cla?pr=128&error=denied#sign");

  const badCode = await app.request(`/api/cla/oauth/callback?code=wrong&state=${state}`, { headers: { Cookie: cookie } });
  assert.equal(badCode.headers.get("Location"), "/cla?pr=128&error=github#sign");
  assert.ok(!cookiesFrom(badCode).get("__Host-velvet_cla_session")?.value);

  app.github.oauthCodes.set("bot-code", "bot-token");
  app.github.oauthUsers.set("bot-token", user(5001, "some-app[bot]", "Bot"));
  const bot = await app.request(`/api/cla/oauth/callback?code=bot-code&state=${state}`, { headers: { Cookie: cookie } });
  assert.equal(bot.headers.get("Location"), "/cla?pr=128&error=github#sign", "a bot account cannot sign in");
});

// ---- Signing ---------------------------------------------------------------------------------

test("a valid submission stores exactly the signature record and nothing personal", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA, 128);
  const response = await sign(app, cookie, { pr: "128" }, { ip: "198.51.100.23" });
  assert.equal(response.status, 200);
  const result = await bodyOf(response);
  assert.equal(result.ok, true);
  assert.equal(result.created, true);
  assert.equal(result.cla_version_sha, CLA_TEXT_SHA256);

  const rows = signatures(app);
  assert.equal(rows.length, 1);
  assert.deepEqual(Object.keys(rows[0]!).sort(), ["cla_version_sha", "github_login", "github_user_id", "ip_hash", "pr_number", "signed_at"]);
  assert.equal(rows[0]!.github_user_id, 1001);
  assert.equal(rows[0]!.github_login, "ada");
  assert.equal(rows[0]!.cla_version_sha, CLA_TEXT_SHA256);
  assert.equal(rows[0]!.signed_at, new Date(START).toISOString());
  assert.equal(rows[0]!.pr_number, 128);
  assert.match(String(rows[0]!.ip_hash), /^[0-9a-f]{64}$/);
  assert.ok(!JSON.stringify(rows).includes("198.51.100.23"), "the address itself is never stored");
  assert.ok(!JSON.stringify(rows).includes("@"), "no email is stored");

  // Turnstile was checked on the server, with the secret, the token, and the caller's address.
  assert.equal(app.github.turnstileCalls.length, 1);
  assert.equal(app.github.turnstileCalls[0]!.get("secret"), "turnstile-secret");
  assert.equal(app.github.turnstileCalls[0]!.get("response"), TURNSTILE_OK);
  assert.equal(app.github.turnstileCalls[0]!.get("remoteip"), "198.51.100.23");

  const page = await (await app.request("/cla?pr=128", { headers: { Cookie: cookie } })).text();
  assert.match(page, /You’re covered\./);
  assert.match(page, /<strong>@ada<\/strong> signed this agreement on 2 December 2026/);
});

test("a browser form post signs and redirects back to the page", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA, 128);
  const body = new URLSearchParams({
    csrf: await csrfFrom(app, cookie),
    cla_version_sha: CLA_TEXT_SHA256,
    agree: "yes",
    pr: "128",
    "cf-turnstile-response": TURNSTILE_OK,
  });
  const response = await app.request("/api/cla/sign", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded", Origin: ORIGIN, Cookie: cookie },
    body: body.toString(),
  });
  assert.equal(response.status, 303);
  assert.equal(response.headers.get("Location"), "/cla?pr=128#sign");
  assert.equal(signatures(app).length, 1);
});

test("signing with a stale or missing agreement version is refused with 409", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA, 128);
  const stale = await sign(app, cookie, { pr: "128", cla_version_sha: "0".repeat(64) });
  assert.equal(stale.status, 409);
  assert.equal((await bodyOf(stale)).error, "version_changed");
  const missing = await sign(app, cookie, { pr: "128", cla_version_sha: "" });
  assert.equal(missing.status, 409);
  assert.equal((await bodyOf(missing)).error, "version_changed");
  assert.equal(signatures(app).length, 0);
});

test("signing twice keeps the first signature", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA);
  // Once signed, the page stops offering the form, so a repeat is a replay of the first post.
  const csrf = await csrfFrom(app, cookie);
  await sign(app, cookie, { csrf, cla_version_sha: CLA_TEXT_SHA256 });
  app.clock.now = START + 60_000;
  const second = await bodyOf(sign(app, cookie, { csrf, cla_version_sha: CLA_TEXT_SHA256 }));
  assert.equal(second.ok, true);
  assert.equal(second.created, false);
  assert.equal(second.signed_at, new Date(START).toISOString());
  assert.equal(signatures(app).length, 1);
});

test("signing needs a live session: none, expired, forged, or sign-in state are all refused", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA);
  const csrf = await csrfFrom(app, cookie);
  const post = (cookieValue: string | null) =>
    app.request("/api/cla/sign", {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded", Accept: "application/json", Origin: ORIGIN, ...(cookieValue ? { Cookie: cookieValue } : {}) },
      body: new URLSearchParams({ csrf, agree: "yes", "cf-turnstile-response": TURNSTILE_OK }).toString(),
    });

  assert.equal((await post(null)).status, 401);

  const [payload, mac] = cookie.split("=")[1]!.split(".") as [string, string];
  const claims = JSON.parse(Buffer.from(payload, "base64url").toString());
  const impersonate = Buffer.from(JSON.stringify({ ...claims, id: 1, login: "0xBreadguy" })).toString("base64url");
  assert.equal((await post(`__Host-velvet_cla_session=${impersonate}.${mac}`)).status, 401, "edited identity");
  assert.equal((await post(`__Host-velvet_cla_session=${await signToken("attacker-secret", claims)}`)).status, 401, "foreign key");
  const stateAsSession = await signToken(SESSION_SECRET, { ...claims, typ: "cla-state" });
  assert.equal((await post(`__Host-velvet_cla_session=${stateAsSession}`)).status, 401, "wrong token purpose");
  // A cookie planted under the plain name must not be read as the __Host- session.
  assert.equal((await post(`velvet_cla_session=${cookie.split("=")[1]}`)).status, 401);

  app.clock.now = START + 15 * 60_000 + 1000;
  const expired = await post(cookie);
  assert.equal(expired.status, 401, "session older than 15 minutes");
  assert.deepEqual(await bodyOf(expired), { ok: false, error: "session" });
  assert.equal(signatures(app).length, 0);
});

test("signing is refused without the CSRF token, with another session's token, or from another origin", async () => {
  const app = createApp();
  const ada = await signIn(app, ADA);
  const grace = await signIn(app, GRACE);
  const graceCsrf = await csrfFrom(app, grace.cookie);

  assert.equal((await sign(app, ada.cookie, { csrf: "" })).status, 403);
  assert.equal((await sign(app, ada.cookie, { csrf: "0".repeat(64) })).status, 403);
  assert.equal((await sign(app, ada.cookie, { csrf: graceCsrf })).status, 403, "a token minted for another session");
  assert.equal((await sign(app, ada.cookie, {}, { origin: "https://evil.example" })).status, 403);
  assert.equal((await sign(app, ada.cookie, {}, { origin: "null" })).status, 403);
  assert.equal(signatures(app).length, 0);
  assert.equal(app.github.turnstileCalls.length, 0, "rejected before Turnstile is consulted");
});

test("signing is refused unless the confirmation box is ticked", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA);
  for (const agree of ["", "no", "on", "true"]) {
    const response = await sign(app, cookie, { agree });
    assert.equal(response.status, 400, `agree=${JSON.stringify(agree)}`);
    assert.deepEqual(await bodyOf(response), { ok: false, error: "confirm" });
  }
  assert.equal(signatures(app).length, 0);
});

test("signing is refused when Turnstile fails, is missing, or cannot be reached", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA);
  assert.equal((await sign(app, cookie, { "cf-turnstile-response": "wrong-token" })).status, 403);
  assert.equal((await sign(app, cookie, { "cf-turnstile-response": "" })).status, 403);
  // D5-11: cross-action probe token or missing-action token is rejected on CLA sign.
  assert.equal((await sign(app, cookie, { "cf-turnstile-response": TURNSTILE_PROBE_OK })).status, 403);
  assert.equal((await sign(app, cookie, { "cf-turnstile-response": TURNSTILE_NO_ACTION })).status, 403);
  app.github.failures.push({ method: "POST", match: /siteverify/, status: 500 });
  const outage = await sign(app, cookie);
  assert.equal(outage.status, 403, "a Turnstile outage fails closed");
  assert.deepEqual(await bodyOf(outage), { ok: false, error: "turnstile" });
  assert.equal(signatures(app).length, 0);
});

test("sign out clears the session", async () => {
  const app = createApp();
  const { cookie } = await signIn(app, ADA);
  const response = await app.request("/api/cla/signout", { method: "POST", headers: { Origin: ORIGIN, Cookie: cookie } });
  assert.equal(response.status, 303);
  assert.equal(cookiesFrom(response).get("__Host-velvet_cla_session")!.value, "");
  assert.match(cookiesFrom(response).get("__Host-velvet_cla_session")!.attributes, /Max-Age=0/);
});

// ---- Signing flips held checks ---------------------------------------------------------------

test("signing turns every open pull request waiting on that person green at once", async () => {
  const app = createApp();
  app.github.addPull(11, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(12, SHA_B, ADA, [{ author: ADA, message: "x\n\nCo-authored-by: Claude <noreply@anthropic.com>" }]);
  app.github.addPull(13, SHA_C, ADA, [{ author: ADA }, { author: GRACE }]);
  for (const number of [11, 12, 13]) await deliver(app, pullEvent(app, number));
  assert.deepEqual(app.github.checkRuns.map((run) => run.conclusion), ["action_required", "action_required", "action_required"]);

  const { cookie } = await signIn(app, ADA, 11);
  const result = await bodyOf(sign(app, cookie, { pr: "11" }));
  assert.deepEqual(result.pull_requests, [
    { pr: 11, outcome: "success" },
    { pr: 12, outcome: "success" },
    { pr: 13, outcome: "action_required" },
  ]);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "success");
  assert.equal(app.github.checkFor(SHA_C)[0]!.conclusion, "action_required", "still waiting on the other author");
  assert.equal(app.github.checkRuns.length, 3, "existing check runs were updated, not duplicated");

  assert.match(app.github.comments.get(11)![0]!.body, /Every contributor on this pull request is covered/);
  assert.equal(app.github.comments.get(11)!.length, 1);
  assert.match(app.github.comments.get(13)![0]!.body, /@grace/);
  assert.ok(!/@ada: please sign/.test(app.github.comments.get(13)![0]!.body));

  const left = app.db.rows<{ pr_number: number; github_user_id: number }>("SELECT pr_number, github_user_id FROM cla_pr_checks");
  assert.deepEqual(left.map((row) => [row.pr_number, row.github_user_id]), [[13, 1002]]);

  // The second author signs and the last one flips too.
  const grace = await signIn(app, GRACE);
  const second = await bodyOf(sign(app, grace.cookie));
  assert.deepEqual(second.pull_requests, [{ pr: 13, outcome: "success" }]);
  assert.equal(app.github.checkFor(SHA_C)[0]!.conclusion, "success");
  assert.equal(app.db.rows("SELECT 1 FROM cla_pr_checks").length, 0);
});

test("the re-check follows a pull request whose head moved, and drops one that closed", async () => {
  const app = createApp();
  app.github.addPull(21, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(22, SHA_B, ADA, [{ author: ADA }]);
  await deliver(app, pullEvent(app, 21));
  await deliver(app, pullEvent(app, 22));
  app.github.addPull(21, SHA_C, ADA, [{ author: ADA }]);
  app.github.pulls.get(22)!.state = "closed";

  const { cookie } = await signIn(app, ADA);
  const result = await bodyOf(sign(app, cookie));
  assert.deepEqual(result.pull_requests, [
    { pr: 21, outcome: "success" },
    { pr: 22, outcome: "closed" },
  ]);
  assert.equal(app.github.checkFor(SHA_C)[0]!.conclusion, "success", "the check lands on the current head");
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "action_required", "a closed pull request is left alone");
  assert.equal(app.db.rows("SELECT 1 FROM cla_pr_checks").length, 0);
});

test("the signature is kept even when GitHub is down during the re-check", async () => {
  const app = createApp();
  app.github.addPull(31, SHA_A, ADA, [{ author: ADA }]);
  await deliver(app, pullEvent(app, 31));
  app.github.failures.push({ method: "POST", match: /access_tokens$/, status: 500 });
  const { cookie } = await signIn(app, ADA);
  const response = await sign(app, cookie);
  assert.equal(response.status, 200);
  assert.deepEqual((await bodyOf(response)).pull_requests, [{ pr: 31, outcome: "error" }]);
  assert.equal(signatures(app).length, 1);
  assert.equal(app.db.rows("SELECT 1 FROM cla_pr_checks").length, 1, "the hold stays for the next push to re-check");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");

  // The next delivery for that pull request turns it green.
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 31, "synchronize")))).conclusion, "success");
});

test("signing drains more than 20 held pull requests without leaving any stranded", async () => {
  const app = createApp();
  const total = 25;
  for (let i = 1; i <= total; i++) {
    const sha = i.toString(16).padStart(40, "a");
    app.github.addPull(100 + i, sha, ADA, [{ author: ADA }]);
    await deliver(app, pullEvent(app, 100 + i));
  }
  assert.equal(app.db.rows("SELECT 1 FROM cla_pr_checks").length, total);

  const { cookie } = await signIn(app, ADA);
  const result = await bodyOf(sign(app, cookie));
  assert.equal(result.pull_requests.length, total);
  assert.ok(result.pull_requests.every((entry: { outcome: string }) => entry.outcome === "success"));
  assert.equal(app.db.rows("SELECT 1 FROM cla_pr_checks").length, 0);
});
