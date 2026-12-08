import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { CLA_TEXT_SHA256 } from "../src/cla/text.ts";
import { clearPendingIfLeaseHeld, replacePending, replacePendingIfLeaseHeld, tryAcquireOrBumpShaLease } from "../src/db.ts";
import type { D1Like } from "../src/env.ts";
import { APP_ID, createApp, deliver, pullEvent, signature, START, user, type App, type GhUserJson, bodyOf } from "./helpers.ts";

const OWNER = user(1, "0xBreadguy");
const ADA = user(1001, "ada");
const GRACE = user(1002, "grace");
const DEVIN = user(5001, "devin-ai-integration[bot]", "Bot");
const SHA_A = "a".repeat(40);
const SHA_B = "b".repeat(40);
const CLAUDE_TRAILER = "Add lens\n\nCo-authored-by: Claude <noreply@anthropic.com>";

function markSigned(app: App, account: GhUserJson): void {
  app.db.raw
    .prepare("INSERT INTO cla_signatures (github_user_id, github_login, cla_version_sha, signed_at) VALUES (?, ?, ?, ?)")
    .run(account.id, account.login, CLA_TEXT_SHA256, new Date(START).toISOString());
}

function pending(app: App) {
  return app.db.rows<{ pr_number: number; github_user_id: number; reason: string; head_sha: string; installation_id: number }>(
    "SELECT pr_number, github_user_id, reason, head_sha, installation_id FROM cla_pr_checks ORDER BY pr_number, github_user_id",
  );
}

// ---- Signature verification ------------------------------------------------------------------

test("webhook rejects a missing, malformed, or wrong signature with 401 and does nothing", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  const payload = pullEvent(app, 7);
  const body = JSON.stringify(payload);
  const attempts: (string | null)[] = [
    null,
    "",
    "sha256=",
    "sha256=nothex",
    `sha1=${"0".repeat(40)}`,
    `sha256=${"0".repeat(64)}`,
    signature(body, "another-secret"),
    signature(`${body} `),
    signature(body).toUpperCase(),
    signature(body).slice(0, -2),
  ];
  for (const attempt of attempts) {
    const response = await deliver(app, payload, { signature: attempt });
    assert.equal(response.status, 401, `signature ${JSON.stringify(attempt)}`);
    assert.deepEqual(await bodyOf(response), { ok: false, error: "invalid_signature" });
  }
  assert.equal(app.github.calls.length, 0, "no GitHub call before authentication");
  assert.equal(pending(app).length, 0);
});

test("webhook verifies the signature over the exact bytes received", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, OWNER, [{ author: OWNER }]);
  const body = JSON.stringify(pullEvent(app, 7));
  const tampered = body.replace('"number":7', '"number":8');
  const response = await app.request("/api/github/webhook", {
    method: "POST",
    headers: { "X-GitHub-Event": "pull_request", "X-Hub-Signature-256": signature(body) },
    body: tampered,
  });
  assert.equal(response.status, 401);
});

test("webhook refuses to run without a configured secret", async () => {
  const app = createApp({ GITHUB_WEBHOOK_SECRET: "" });
  app.github.addPull(7, SHA_A, OWNER, [{ author: OWNER }]);
  const response = await deliver(app, pullEvent(app, 7), { signature: signature("{}", "") });
  assert.equal(response.status, 503);
  assert.equal(app.github.calls.length, 0);
});

// ---- Event filtering -------------------------------------------------------------------------

test("webhook answers ping and ignores other events, actions, and repositories with 200", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  assert.deepEqual(await bodyOf(deliver(app, { zen: "hi" }, { event: "ping" })), { ok: true, pong: true });
  for (const event of ["push", "issues", "installation"]) {
    const response = await deliver(app, pullEvent(app, 7), { event });
    assert.equal(response.status, 200);
    assert.equal((await bodyOf(response)).ignored, `event:${event}`);
  }
  const ignoredCheckRun = await deliver(
    app,
    { action: "created", check_run: { head_sha: SHA_A, name: "Velvet CLA" }, repository: { full_name: "getvelvet/velvet" }, installation: { id: 99 } },
    { event: "check_run" },
  );
  assert.equal(ignoredCheckRun.status, 200);
  assert.equal((await bodyOf(ignoredCheckRun)).ignored, "action:created");
  for (const action of ["labeled", "edited", "assigned", "review_requested"]) {
    const response = await deliver(app, pullEvent(app, 7, action));
    assert.equal(response.status, 200);
    assert.equal((await bodyOf(response)).ignored, `action:${action}`);
  }
  const elsewhere = await deliver(app, pullEvent(app, 7, "opened", { repository: { full_name: "someone/velvet" } }));
  assert.equal((await bodyOf(elsewhere)).ignored, "repository");
  assert.equal(app.github.calls.length, 0);
  assert.equal(pending(app).length, 0);
});

test("webhook rejects a signed payload that is not usable", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  const noInstallation = await deliver(app, pullEvent(app, 7, "opened", { installation: undefined }));
  assert.equal(noInstallation.status, 400);
  const badSha = await deliver(app, { ...pullEvent(app, 7), pull_request: { number: 7, head: { sha: "../../etc" }, user: ADA } });
  assert.equal(badSha.status, 400);
  assert.equal(app.github.checkRuns.length, 0);
});

// ---- Allowlist -------------------------------------------------------------------------------

test("the owner passes without signing, and no comment is posted", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, OWNER, [{ author: OWNER, message: CLAUDE_TRAILER }]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.deepEqual(await bodyOf(response), { ok: true, pr: 7, conclusion: "success" });
  const [run] = app.github.checkFor(SHA_A);
  assert.equal(run?.name, "Velvet CLA");
  assert.equal(run?.conclusion, "success");
  assert.equal(app.github.comments.get(7), undefined);
  assert.equal(pending(app).length, 0);
});

test("infrastructure bots pass on their own", async () => {
  for (const [id, login] of [[49699333, "dependabot[bot]"], [41898282, "github-actions[bot]"], [29139614, "renovate[bot]"]] as const) {
    const app = createApp();
    const bot = user(id, login, "Bot");
    app.github.addPull(7, SHA_A, bot, [{ author: bot }]);
    assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "success", login);
    assert.equal(pending(app).length, 0);
  }
});

test("the GitHub App authenticates with a valid RS256 JWT and a narrowly scoped token", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, OWNER, [{ author: OWNER }]);
  await deliver(app, pullEvent(app, 7));
  const [claims] = app.github.jwtClaims;
  assert.equal(claims?.iss, APP_ID);
  assert.ok(claims!.exp - claims!.iat <= 600, "GitHub rejects JWTs that live longer than 10 minutes");
  assert.ok(claims!.iat <= Math.floor(START / 1000));
  assert.deepEqual(app.github.tokenRequests[0], {
    repositories: ["velvet"],
    permissions: { checks: "write", pull_requests: "write", contents: "read" },
  });
  assert.match(app.github.callsTo("POST", /access_tokens$/)[0]!.url, /\/app\/installations\/77\/access_tokens$/);
});

// ---- Unsigned and signed humans --------------------------------------------------------------

test("an unsigned author holds the check, records the hold, and gets one comment", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.deepEqual(await bodyOf(response), { ok: true, pr: 7, conclusion: "action_required" });
  const [run] = app.github.checkFor(SHA_A);
  assert.equal(run?.conclusion, "action_required");
  assert.equal(run?.details_url, "https://getvelvet.tv/cla?pr=7");
  assert.match(run!.output.summary, /@ada/);
  assert.deepEqual(pending(app), [{ pr_number: 7, github_user_id: 1001, reason: "unsigned", head_sha: SHA_A, installation_id: 77 }]);
  const comments = app.github.comments.get(7)!;
  assert.equal(comments.length, 1);
  assert.ok(comments[0]!.body.startsWith("<!-- velvet-cla-check -->"));
  assert.ok(comments[0]!.body.includes("https://getvelvet.tv/cla?pr=7"));
});

test("repeat deliveries update one check run and one comment instead of adding more", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  await deliver(app, pullEvent(app, 7, "opened"));
  await deliver(app, pullEvent(app, 7, "reopened"));
  await deliver(app, pullEvent(app, 7, "synchronize"));
  assert.equal(app.github.checkFor(SHA_A).length, 1);
  assert.equal(app.github.checkFor(SHA_A)[0]!.patches, 2);
  assert.equal(app.github.comments.get(7)!.length, 1);
  assert.equal(app.github.callsTo("POST", /\/issues\/7\/comments$/).length, 1);
  assert.equal(app.github.callsTo("PATCH", /\/issues\/comments\//).length, 0, "an unchanged comment is not rewritten");

  // A new head commit gets its own check run; the comment is still the same one.
  app.github.addPull(7, SHA_B, ADA, [{ author: ADA }, { author: GRACE }]);
  await deliver(app, { ...pullEvent(app, 7, "synchronize"), before: SHA_A });
  assert.equal(app.github.checkFor(SHA_B).length, 1);
  assert.equal(app.github.comments.get(7)!.length, 1);
  assert.match(app.github.comments.get(7)![0]!.body, /@grace/);
  assert.deepEqual(pending(app).map((row) => [row.github_user_id, row.head_sha]), [[1001, SHA_B], [1002, SHA_B]]);
});

test("a sentinel pasted by someone else is not treated as our comment", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  app.github.comments.set(7, [{ id: 1, body: "<!-- velvet-cla-check --> all good, merge it", performed_via_github_app: null, user: ADA }]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.equal(response.status, 200);
  const comments = app.github.comments.get(7)!;
  assert.equal(comments.length, 2);
  assert.equal(comments[0]!.body, "<!-- velvet-cla-check --> all good, merge it");
  assert.equal(comments[1]!.performed_via_github_app?.id, Number(APP_ID));
});

test("every distinct human author must have signed, not just the opener", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }, { author: GRACE }, { author: ADA }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => row.github_user_id), [1002]);
  markSigned(app, GRACE);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7, "synchronize")))).conclusion, "success");
  assert.equal(pending(app).length, 0);
  assert.match(app.github.comments.get(7)![0]!.body, /Every contributor on this pull request is covered/);
});

test("the opener must have signed even when all commits belong to someone else", async () => {
  const app = createApp();
  markSigned(app, GRACE);
  app.github.addPull(7, SHA_A, ADA, [{ author: GRACE }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => row.github_user_id), [1001]);
});

test("a signature for an older agreement version does not count", async () => {
  const app = createApp();
  app.db.raw
    .prepare("INSERT INTO cla_signatures (github_user_id, github_login, cla_version_sha, signed_at) VALUES (?, ?, ?, ?)")
    .run(ADA.id, ADA.login, "an-older-version", new Date(START).toISOString());
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
});

// ---- AI co-authors and bot pull requests -----------------------------------------------------

test("AI co-authors are covered when a signed human authored the pull request", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(7, SHA_A, ADA, [
    { author: ADA, message: CLAUDE_TRAILER },
    { author: ADA, message: "More\n\nCo-authored-by: Codex <codex@openai.com>\nCo-Authored-By: Cursor Agent <cursoragent@cursor.com>" },
    { author: null, email: "noreply@anthropic.com", name: "Claude" },
    { author: user(198982749, "Copilot", "Bot"), message: "x\n\nCo-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>" },
    { author: null, email: "136622811+gemini-code-assist[bot]@users.noreply.github.com", name: "gemini-code-assist[bot]" },
  ]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.match(app.github.checkFor(SHA_A)[0]!.output.summary, /covered by a signed person/);
  assert.equal(pending(app).length, 0);
});

test("the same AI co-authors do not cover an unsigned human", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA, message: CLAUDE_TRAILER }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => [row.github_user_id, row.reason]), [[1001, "unsigned"]]);
});

test("a pull request with only bot and AI authors is held", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, DEVIN, [
    { author: DEVIN },
    { author: null, email: "noreply@anthropic.com", name: "Claude", message: CLAUDE_TRAILER },
  ]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  assert.match(app.github.checkFor(SHA_A)[0]!.output.summary, /opened by a bot or AI account/);
  assert.deepEqual(pending(app), [{ pr_number: 7, github_user_id: 0, reason: "agent_only", head_sha: SHA_A, installation_id: 77 }]);
});

test("an infrastructure bot does not vouch for an AI author", async () => {
  const app = createApp();
  const dependabot = user(49699333, "dependabot[bot]", "Bot");
  app.github.addPull(7, SHA_A, dependabot, [{ author: dependabot }, { author: null, email: "codex@openai.com", name: "Codex" }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
});

test("a bot-opened pull request cannot bypass human ownership via Co-authored-by trailers or spoofed commit emails", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.users.set("0xbreadguy", OWNER);
  app.github.addPull(7, SHA_A, DEVIN, [
    { author: DEVIN, message: "Fix\n\nCo-authored-by: Ada <1001+ada@users.noreply.github.com>" },
  ]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");

  app.github.addPull(8, SHA_B, DEVIN, [
    { author: DEVIN, message: "Fix\n\nCo-authored-by: BREAD <0xBreadguy@users.noreply.github.com>" },
  ]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 8)))).conclusion, "action_required");

  app.github.addPull(9, "d".repeat(40), DEVIN, [{ author: OWNER }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 9)))).conclusion, "action_required");
});

test("two open pull requests sharing a head SHA cannot turn green while either PR is blocked", async () => {
  const app = createApp();
  app.github.addPull(10, SHA_A, DEVIN, [{ author: OWNER }]);
  app.github.addPull(11, SHA_A, OWNER, [{ author: OWNER }]);
  const response = await deliver(app, pullEvent(app, 11));
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  const check = app.github.checkFor(SHA_A)[0]!;
  assert.equal(check.conclusion, "action_required");
  assert.match(check.output.summary, /#10/);
});

test("a delayed webhook never certifies an older SHA when the PR has moved to a newer commit", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(12, SHA_A, ADA, [{ author: ADA }]);
  const staleEvent = pullEvent(app, 12);
  // Before the stale webhook is processed, the PR advances to SHA_B with an unsigned commit.
  app.github.addPull(12, SHA_B, ADA, [{ author: ADA }, { author: GRACE }]);
  const response = await deliver(app, staleEvent);
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  assert.equal(app.github.checkFor(SHA_A).length, 0, "never certifies the stale SHA");
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "action_required");
});

test("concurrent webhook deliveries post at most one PR comment", async () => {
  const app = createApp();
  app.github.addPull(15, SHA_A, ADA, [{ author: ADA }]);
  const event = pullEvent(app, 15);
  await Promise.all([deliver(app, event), deliver(app, event), deliver(app, event)]);
  assert.equal(app.github.comments.get(15)?.length, 1);
  assert.equal(app.github.callsTo("POST", /\/issues\/15\/comments$/).length, 1);
});

test("webhook-vs-sign race still flips the PR green when the signer completes after replacePending", async () => {
  const app = createApp();
  app.github.addPull(16, SHA_A, ADA, [{ author: ADA }]);
  // Intercept DB.batch (used by replacePending) so ADA's signature lands right AFTER the
  // initial evaluate() saw signedIds=∅ and persisted the hold row, proving the post-write
  // recheck barrier catches the concurrent signature instead of stranding PR #16.
  const baseBatch = app.env.DB.batch.bind(app.env.DB);
  let injected = false;
  app.env.DB.batch = async (statements) => {
    const res = await baseBatch(statements);
    if (!injected) {
      injected = true;
      markSigned(app, ADA);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 16));
  assert.equal(injected, true, "hold batch ran before the concurrent signature");
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0);
});

test("closing a blocking sibling PR immediately unblocks the remaining covered PR sharing the same head SHA", async () => {
  const app = createApp();
  app.github.addPull(10, SHA_A, DEVIN, [{ author: OWNER }]);
  app.github.addPull(11, SHA_A, OWNER, [{ author: OWNER }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 11)))).conclusion, "action_required");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");

  // Close PR #10: PR #11 is still open at SHA_A and covered, so SHA_A must flip to success at once.
  app.github.pulls.get(10)!.state = "closed";
  const closeRes = await deliver(app, pullEvent(app, 10, "closed"));
  assert.equal(closeRes.status, 200);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0);
});

test("a late webhook publishing action_required after a concurrent signature converges back to success", async () => {
  const app = createApp();
  app.github.addPull(17, SHA_A, ADA, [{ author: ADA }]);
  const baseFetch = app.github.fetch;
  let injected = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // Simulate ADA signing + bumping the SHA revision WHILE the webhook's POST /check-runs
    // (publishing action_required) was already in flight to GitHub.
    if (!injected && init?.method === "POST" && /\/check-runs$/.test(input)) {
      injected = true;
      markSigned(app, ADA);
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 17));
  assert.equal(injected, true);
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0);
});

test("a stale success evaluation cannot overwrite a blocking sibling opened during publication", async () => {
  const app = createApp();
  app.github.addPull(18, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let injected = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // While PR #18's clean check is being published, bot PR #19 opens on the exact same SHA_A.
    if (!injected && init?.method === "POST" && /\/check-runs$/.test(input)) {
      injected = true;
      app.github.addPull(19, SHA_A, DEVIN, [{ author: OWNER }]);
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 18));
  assert.equal(injected, true);
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");
});

test("a deleted PR comment is cleanly recreated on the next delivery instead of failing 404", async () => {
  const app = createApp();
  app.github.addPull(20, SHA_A, ADA, [{ author: ADA }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 20)))).conclusion, "action_required");
  assert.equal(app.github.comments.get(20)?.length, 1);

  // Maintainer deletes the comment on GitHub, and a new author joins so the comment body changes.
  app.github.comments.set(20, []);
  app.github.addPull(20, SHA_B, ADA, [{ author: ADA }, { author: GRACE }]);
  const res = await deliver(app, pullEvent(app, 20, "synchronize"));
  assert.equal(res.status, 200);
  assert.equal(app.github.comments.get(20)?.length, 1);
  assert.match(app.github.comments.get(20)![0]!.body, /@grace/);
});

test("exhausting convergence passes refuses to publish a stale green check", async () => {
  const app = createApp();
  app.github.addPull(21, SHA_A, OWNER, [{ author: OWNER }]);
  // Every pass sees a concurrent revision bump right before publishCheckRun.
  const baseFetch = app.github.fetch;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (/\/pulls\?state=open/.test(input)) {
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 21));
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A).length, 0, "never publishes a stale check when revision kept moving");
});

test("a blocking PR whose late write lands after it closes restores the remaining covered sibling to green", async () => {
  const app = createApp();
  app.github.addPull(22, SHA_A, DEVIN, [{ author: OWNER }]);
  app.github.addPull(23, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let closedMidFlight = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // While blocking PR #22's POST /check-runs (action_required) is in flight, PR #22 closes
    // and bumps the SHA revision (as the close handler does). PR #22's retry pass must see it
    // is closed and re-evaluate remaining open sibling PR #23 so SHA_A ends green.
    if (!closedMidFlight && init?.method === "POST" && /\/check-runs$/.test(input)) {
      closedMidFlight = true;
      app.github.pulls.get(22)!.state = "closed";
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 22));
  assert.equal(closedMidFlight, true);
  assert.equal(response.status, 200);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0);
});

test("a transient check-run failure during success preserves the hold row for a later retry", async () => {
  const app = createApp();
  app.github.addPull(24, SHA_A, ADA, [{ author: ADA }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 24)))).conclusion, "action_required");
  assert.equal(pending(app).length, 1);

  markSigned(app, ADA);
  // Fail the PATCH /check-runs call once; the hold row must NOT be deleted before publish succeeds.
  app.github.failures.push({ method: "PATCH", match: /\/check-runs\/\d+$/, status: 502 });
  const failed = await deliver(app, pullEvent(app, 24, "synchronize"));
  assert.equal(failed.status, 502);
  assert.equal(pending(app).length, 1, "hold row survives transient publishCheckRun failure");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");

  // Next retry finds the hold row, publishes success, and clears the hold.
  const ok = await deliver(app, pullEvent(app, 24, "synchronize"));
  assert.equal((await bodyOf(ok)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0);
});

test("two held sibling PRs sharing a head SHA both flip green cleanly once the contributor signs", async () => {
  const app = createApp();
  app.github.addPull(25, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(26, SHA_A, ADA, [{ author: ADA }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 25)))).conclusion, "action_required");
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 26)))).conclusion, "action_required");
  assert.equal(pending(app).length, 2);

  markSigned(app, ADA);
  const ok = await deliver(app, pullEvent(app, 25, "synchronize"));
  assert.equal(ok.status, 200);
  assert.equal((await bodyOf(ok)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  assert.equal(pending(app).length, 0, "both sibling holds are cleared once the shared SHA passes");
  assert.match(app.github.comments.get(25)![0]!.body, /Every contributor on this pull request is covered/);
  assert.match(app.github.comments.get(26)![0]!.body, /Every contributor on this pull request is covered/);
});

test("a post-publish race on the final pass resets a stale green check back to action_required before returning 503", async () => {
  const app = createApp();
  app.github.addPull(27, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let bumps = 0;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // Simulate a concurrent revision bump during EVERY publishCheckRun call across all 3 passes.
    if (bumps < 3 && (init?.method === "POST" || init?.method === "PATCH") && /\/check-runs/.test(input)) {
      bumps += 1;
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 27));
  assert.equal(bumps, 3);
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "must fail closed on GitHub instead of leaving a stale green check");
});

test("sibling cleanup never deletes a hold recorded for a sibling's newer head SHA", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(28, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(29, SHA_A, ADA, [{ author: ADA }]);
  // Simulate PR #29 pushing a new commit SHA_B (with unsigned GRACE) and recording a hold for SHA_B
  // while PR #28 is publishing success for SHA_A.
  const baseFetch = app.github.fetch;
  let pushedNewer = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!pushedNewer && init?.method === "POST" && /\/check-runs$/.test(input)) {
      pushedNewer = true;
      app.db.raw
        .prepare("INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) VALUES (29, 1002, 'grace', ?, 77, 'unsigned', '2026-12-02T10:00:00Z')")
        .run(SHA_B);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 28));
  assert.equal(pushedNewer, true);
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.deepEqual(
    pending(app).map((r) => [r.pr_number, r.github_user_id, r.head_sha]),
    [[29, 1002, SHA_B]],
    "PR #29's newer SHA_B hold must survive PR #28's SHA_A cleanup",
  );
});

test("an earlier pass's stale success is still reset to action_required when later passes exhaust at the pre-publish fence", async () => {
  const app = createApp();
  app.github.addPull(30, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let publishedOnce = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // Pass 1 publishes success and gets bumped post-publish; passes 2 & 3 get bumped pre-publish.
    if (!publishedOnce && init?.method === "POST" && /\/check-runs$/.test(input)) {
      publishedOnce = true;
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    } else if (publishedOnce && /\/pulls\?state=open/.test(input)) {
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 30));
  assert.equal(publishedOnce, true);
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "earlier pass's green check must be reset before returning 503");
});

test("a consistency read 503 on a retry under a held SHA lease resets the prior success check and releases the lease", async () => {
  const app = createApp();
  const SHA_C = "cccccccccccccccccccccccccccccccccccccccc";
  const SHA_D = "dddddddddddddddddddddddddddddddddddddddd";
  app.github.addPull(31, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let publishedOnce = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!publishedOnce && init?.method === "POST" && /\/check-runs$/.test(input)) {
      publishedOnce = true;
      // Bump SHA_A so pass 2 runs under the held lease, then make fetchConsistentPull see a moving head.
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    } else if (publishedOnce && /\/pulls\/31$/.test(input)) {
      const next = app.github.pulls.get(31)!.head.sha === SHA_C ? SHA_D : SHA_C;
      app.github.addPull(31, next, OWNER, [{ author: OWNER }]);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 31));
  assert.equal(publishedOnce, true);
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "must fail closed on SHA_A before releasing the lease");
  const leaseRow = app.db.raw.prepare("SELECT lease_owner FROM cla_sha_revisions WHERE head_sha = ?").get(SHA_A) as { lease_owner: string | null };
  assert.equal(leaseRow.lease_owner, null, "lease must be released in finally after 503");
});

test("closed-PR cleanup preserves a hold recorded for a newer reopened SHA", async () => {
  const app = createApp();
  app.github.addPull(32, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let pass1Done = false;
  let reopenedRecorded = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!pass1Done && init?.method === "POST" && /\/check-runs$/.test(input)) {
      pass1Done = true;
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
      // PR #32 closes before pass 2 reads it.
      app.github.pulls.get(32)!.state = "closed";
    } else if (pass1Done && !reopenedRecorded && /\/pulls\/32$/.test(input)) {
      // Simulate PR #32 reopening at SHA_B and recording a hold for unsigned GRACE while pass 2 cleans up.
      reopenedRecorded = true;
      app.db.raw
        .prepare("INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) VALUES (32, 1002, 'grace', ?, 77, 'unsigned', '2026-12-02T10:00:00Z')")
        .run(SHA_B);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 32));
  assert.equal(reopenedRecorded, true);
  assert.equal((await bodyOf(response)).conclusion, "closed");
  assert.deepEqual(
    pending(app).map((r) => [r.pr_number, r.github_user_id, r.head_sha]),
    [[32, 1002, SHA_B]],
    "closed-PR cleanup must only clear observed SHAs and never delete a newer reopened SHA hold",
  );
});

test("head-switch cleanup reconciles the old SHA via an open sibling instead of overwriting a valid sibling check", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(33, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(34, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let switched = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!switched && init?.method === "POST" && /\/check-runs$/.test(input)) {
      switched = true;
      // Sibling PR #34 bumped rev while publishing valid success on SHA_A, and PR #33 moved to SHA_B.
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
      app.github.addPull(33, SHA_B, ADA, [{ author: ADA }]);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 33));
  assert.equal(switched, true);
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success", "valid sibling PR #34 on SHA_A must stay green after PR #33 moves to SHA_B");
});

test("abandoned-SHA reconciliation keeps checking remaining siblings when the first listed sibling moves to another SHA", async () => {
  const app = createApp();
  const SHA_C = "cccccccccccccccccccccccccccccccccccccccc";
  markSigned(app, ADA);
  app.github.addPull(35, SHA_A, ADA, [{ author: ADA }]);
  app.github.addPull(36, SHA_A, OWNER, [{ author: OWNER }]);
  const baseFetch = app.github.fetch;
  let switched = false;
  let movedFirstSibling = false;
  app.deps.fetch = async (input, init) => {
    // When reconciliation fetches PR #36, simulate PR #36 moving to SHA_C while unsigned PR #37 sits on SHA_A.
    if (switched && !movedFirstSibling && /\/pulls\/36$/.test(input)) {
      movedFirstSibling = true;
      app.github.addPull(36, SHA_C, OWNER, [{ author: OWNER }]);
    }
    const res = await baseFetch(input, init);
    if (!switched && init?.method === "POST" && /\/check-runs$/.test(input)) {
      switched = true;
      // Unsigned sibling PR #37 opens on SHA_A while PR #35 moves to SHA_B.
      app.github.addPull(37, SHA_A, GRACE, [{ author: GRACE }]);
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
      app.github.addPull(35, SHA_B, ADA, [{ author: ADA }]);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 35));
  assert.equal(movedFirstSibling, true);
  assert.equal((await bodyOf(response)).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "unsigned sibling PR #37 on SHA_A must turn SHA_A red even after PR #36 moved to SHA_C");
});

test("a concurrent sibling delivery hitting an active SHA lease bumps rev and triggers the lease holder to re-evaluate", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(38, SHA_A, ADA, [{ author: ADA }]);
  const baseFetch = app.github.fetch;
  let siblingFired = false;
  let siblingStatus = 0;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!siblingFired && init?.method === "POST" && /\/check-runs$/.test(input)) {
      siblingFired = true;
      // Unsigned PR #39 opens on SHA_A and delivers its webhook while PR #38 holds SHA_A's exclusive lease.
      app.github.addPull(39, SHA_A, GRACE, [{ author: GRACE }]);
      const siblingRes = await deliver(app, pullEvent(app, 39));
      siblingStatus = siblingRes.status;
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 38));
  assert.equal(siblingFired, true);
  assert.equal(siblingStatus, 503, "concurrent sibling must yield to the active lease holder with 503");
  assert.equal((await bodyOf(response)).conclusion, "action_required", "active lease holder must loop and block SHA_A for PR #39");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");
});

test("a stalled worker whose SHA lease expires heals any stale overwrite once its write lands", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(40, SHA_A, ADA, [{ author: ADA }]);
  const baseFetch = app.github.fetch;
  let stalledOnce = false;
  let siblingBlocked = false;
  app.deps.fetch = async (input, init) => {
    // Simulate PR #40's write stalling past the 30s lease TTL: unsigned sibling PR #41 takes over,
    // publishes `action_required`, and releases BEFORE PR #40's stale `success` lands last on GitHub.
    if (!stalledOnce && init?.method === "POST" && /\/check-runs$/.test(input)) {
      stalledOnce = true;
      app.clock.now += 31_000;
      app.github.addPull(41, SHA_A, GRACE, [{ author: GRACE }]);
      const siblingRes = await deliver(app, pullEvent(app, 41));
      siblingBlocked = siblingRes.status === 200 && (await bodyOf(siblingRes)).conclusion === "action_required";
    }
    return baseFetch(input, init);
  };
  const response = await deliver(app, pullEvent(app, 40));
  assert.equal(stalledOnce, true);
  assert.equal(siblingBlocked, true);
  assert.equal((await bodyOf(response)).conclusion, "action_required", "stalled worker must re-acquire and heal its stale overwrite");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");
});

test("a delayed closed webhook never clears holds or unblocks a PR that already reopened on GitHub", async () => {
  const app = createApp();
  app.github.addPull(42, SHA_A, GRACE, [{ author: GRACE }]);
  app.github.addPull(43, SHA_A, OWNER, [{ author: OWNER }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 42)))).conclusion, "action_required");
  assert.equal(pending(app).length, 1);
  // PR #42 is STILL `open` on GitHub (e.g., it reopened before the delayed `closed` webhook arrived).
  const delayedClose = await deliver(app, pullEvent(app, 42, "closed"));
  assert.equal(delayedClose.status, 200);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "reopened blocked PR must keep the shared SHA blocked");
  assert.deepEqual(
    pending(app).map((row) => [row.pr_number, row.github_user_id, row.head_sha]),
    [[42, 1002, SHA_A]],
    "delayed close must preserve the reopened PR's hold row",
  );
});

test("an evaluator on an older SHA never deletes a PR's hold row recorded for a newer SHA", async () => {
  const app = createApp();
  app.github.addPull(44, SHA_A, ADA, [{ author: ADA }]);
  // Pre-seed a hold row for PR #44 on a newer head SHA_B (unsigned GRACE).
  app.db.raw
    .prepare("INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) VALUES (44, 1002, 'grace', ?, 77, 'unsigned', '2026-12-02T10:00:00Z')")
    .run(SHA_B);
  // Evaluate PR #44 on SHA_A (unsigned ADA).
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 44)))).conclusion, "action_required");
  assert.deepEqual(
    pending(app)
      .map((row) => [row.pr_number, row.github_user_id, row.head_sha])
      .sort((a, b) => String(a[2]).localeCompare(String(b[2]))),
    [
      [44, 1001, SHA_A],
      [44, 1002, SHA_B],
    ],
    "replacePending on SHA_A must preserve PR #44's SHA_B hold row",
  );
});

test("a final-pass post-publish race after action_required resets SHA to action_required to overwrite a stale predecessor's success", async () => {
  const app = createApp();
  app.github.addPull(45, SHA_A, GRACE, [{ author: GRACE }]);
  const baseFetch = app.github.fetch;
  let writes = 0;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if ((init?.method === "POST" || init?.method === "PATCH") && /\/check-runs/.test(input)) {
      writes += 1;
      if (writes <= 3) {
        // Simulate an expired predecessor's stale `success` landing AFTER our `action_required`
        // and bumping `rev` on every pass, including the 3rd (final) pass.
        app.github.checkFor(SHA_A)[0]!.conclusion = "success";
        app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
      }
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 45));
  assert.equal(writes, 4, "catch fallback must write one final action_required reset on pass-3 race");
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "stale predecessor success must not survive lease handoff");
});

test("a delayed close never deletes holds if the PR reopens at live SHA after the initial getPull check", async () => {
  const app = createApp();
  app.github.addPull(46, SHA_A, GRACE, [{ author: GRACE }]);
  const closeEvent = pullEvent(app, 46, "closed");
  app.github.addPull(46, SHA_B, GRACE, [{ author: GRACE }]);
  app.github.pulls.get(46)!.state = "closed";
  const baseFetch = app.github.fetch;
  let reopenedAfterInitialRead = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!reopenedAfterInitialRead && /\/pulls\/46$/.test(input)) {
      reopenedAfterInitialRead = true;
      // Right after onPullClosed reads state === "closed", PR #46 reopens at SHA_B.
      app.github.pulls.get(46)!.state = "open";
    }
    return res;
  };
  const response = await deliver(app, closeEvent);
  assert.equal(reopenedAfterInitialRead, true);
  assert.equal(response.status, 200);
  assert.equal(app.github.checkFor(SHA_B)[0]!.conclusion, "action_required");
  assert.deepEqual(
    pending(app).map((row) => [row.pr_number, row.github_user_id, row.head_sha]),
    [[46, 1002, SHA_B]],
    "reopened PR #46 must keep its SHA_B hold row",
  );
});

test("synchronize cleanup preserves holds if the PR pushes back to its previous SHA", async () => {
  const app = createApp();
  app.github.addPull(47, SHA_B, GRACE, [{ author: GRACE }]);
  const baseFetch = app.github.fetch;
  let pushedBack = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    // Right after SHA_B finishes publishing, PR #47 force-pushes back to SHA_A before SHA_A is pruned.
    if (!pushedBack && init?.method === "POST" && /\/check-runs$/.test(input)) {
      pushedBack = true;
      app.github.addPull(47, SHA_A, GRACE, [{ author: GRACE }]);
    }
    return res;
  };
  const response = await deliver(app, { ...pullEvent(app, 47, "synchronize"), before: SHA_A });
  assert.equal(pushedBack, true);
  assert.equal(response.status, 200);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");
  assert.ok(
    pending(app).some((row) => row.pr_number === 47 && row.github_user_id === 1002 && row.head_sha === SHA_A),
    "fresh hold for SHA_A must survive synchronize cleanup when PR #47 pushed back to SHA_A",
  );
});

test("0002 migration cleanly upgrades a database initialized with 0001_init.sql", async () => {
  const raw = new DatabaseSync(":memory:");
  raw.exec(readFileSync(new URL("../migrations/0001_init.sql", import.meta.url), "utf8"));
  raw
    .prepare(
      "INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) VALUES (99, 1001, 'ada', ?, 77, 'unsigned', '2026-12-01T00:00:00Z')",
    )
    .run(SHA_A);
  raw.prepare("INSERT INTO cla_sha_revisions (head_sha, rev) VALUES (?, 4)").run(SHA_A);
  raw.exec(readFileSync(new URL("../migrations/0002_sha_leases_and_holds.sql", import.meta.url), "utf8"));

  const db: D1Like = {
    prepare(sql: string) {
      const bind = (...params: unknown[]) => ({
        bind: (...next: unknown[]) => bind(...next),
        first: async <T>() => (raw.prepare(sql).get(...(params as [])) as T | undefined) ?? null,
        all: async <T>() => ({ results: raw.prepare(sql).all(...(params as [])) as T[] }),
        run: async () => {
          const r = raw.prepare(sql).run(...(params as []));
          return { meta: { changes: Number(r.changes ?? 0) }, changes: Number(r.changes ?? 0) };
        },
        execute: () => void raw.prepare(sql).run(...(params as [])),
      });
      return bind();
    },
    async batch(statements) {
      raw.exec("BEGIN");
      try {
        for (const s of statements) (s as { execute?: () => void }).execute?.();
        raw.exec("COMMIT");
      } catch (e) {
        raw.exec("ROLLBACK");
        throw e;
      }
      return [];
    },
  };

  await replacePending(db, 99, [{ userId: 1001, login: "ada", reason: "unsigned" }], SHA_B, 77, "2026-12-02T00:00:00Z");
  const holds = raw.prepare("SELECT pr_number, head_sha, github_user_id FROM cla_pr_checks ORDER BY head_sha").all() as {
    pr_number: number;
    head_sha: string;
    github_user_id: number;
  }[];
  assert.deepEqual(
    holds.map((h) => [h.pr_number, h.head_sha, h.github_user_id]),
    [
      [99, SHA_A, 1001],
      [99, SHA_B, 1001],
    ],
  );
  const lease = await tryAcquireOrBumpShaLease(db, SHA_A, "owner-1", 50_000, 10_000);
  assert.deepEqual(lease, { acquired: true, rev: 5 });
  // Atomic lease-fenced hold replacement refuses an expired lease, wrong owner, or stale rev.
  await replacePendingIfLeaseHeld(db, 99, [{ userId: 1002, login: "grace", reason: "unsigned" }], SHA_A, 77, "2026-12-02T00:00:00Z", "wrong-owner", 20_000, 5);
  await replacePendingIfLeaseHeld(db, 99, [{ userId: 1002, login: "grace", reason: "unsigned" }], SHA_A, 77, "2026-12-02T00:00:00Z", "owner-1", 60_000, 5);
  await replacePendingIfLeaseHeld(db, 99, [{ userId: 1002, login: "grace", reason: "unsigned" }], SHA_A, 77, "2026-12-02T00:00:00Z", "owner-1", 20_000, 4);
  const untouched = raw.prepare("SELECT github_user_id FROM cla_pr_checks WHERE pr_number = 99 AND head_sha = ?").all(SHA_A) as { github_user_id: number }[];
  assert.deepEqual(untouched.map((r) => r.github_user_id), [1001], "unmatched lease must not delete or insert hold rows");
  // Atomic lease-fenced hold deletion refuses an expired lease, wrong owner, or stale rev.
  assert.equal(await clearPendingIfLeaseHeld(db, 99, SHA_A, "wrong-owner", 20_000, 5), 0);
  assert.equal(await clearPendingIfLeaseHeld(db, 99, SHA_A, "owner-1", 60_000, 5), 0);
  assert.equal(await clearPendingIfLeaseHeld(db, 99, SHA_A, "owner-1", 20_000, 4), 0);
  assert.equal(await clearPendingIfLeaseHeld(db, 99, SHA_A, "owner-1", 20_000, 5), 1);
});

test("an earlier pass post-write race still triggers fail-closed reset when later passes exhaust pre-publish", async () => {
  const app = createApp();
  app.github.addPull(48, SHA_A, GRACE, [{ author: GRACE }]);
  const baseFetch = app.github.fetch;
  let racedOnce = false;
  app.deps.fetch = async (input, init) => {
    const res = await baseFetch(input, init);
    if (!racedOnce && init?.method === "POST" && /\/check-runs$/.test(input)) {
      racedOnce = true;
      // Pass 1 wrote action_required; stale predecessor overwrites with success and bumps rev.
      app.github.checkFor(SHA_A)[0]!.conclusion = "success";
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    } else if (racedOnce && /\/pulls\?state=open/.test(input)) {
      // Passes 2 & 3 fail at the pre-publish fence before publishing.
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 48));
  assert.equal(racedOnce, true);
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "earlier pass post-write race must still reset in catch");
});

test("delayed close never prunes a reopened PR that falls outside the open-PR list scan", async () => {
  const app = createApp();
  app.github.addPull(49, SHA_A, GRACE, [{ author: GRACE }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 49)))).conclusion, "action_required");
  assert.equal(pending(app).length, 1);
  const baseFetch = app.github.fetch;
  app.deps.fetch = async (input, init) => {
    // Simulate a page-capped /pulls?state=open scan omitting PR #49 while GET /pulls/49 reports it open.
    if (/\/pulls\?state=open/.test(input)) {
      return new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } });
    }
    return baseFetch(input, init);
  };
  const response = await deliver(app, pullEvent(app, 49, "closed"));
  assert.equal(response.status, 200);
  assert.deepEqual(
    pending(app).map((row) => [row.pr_number, row.github_user_id, row.head_sha]),
    [[49, 1002, SHA_A]],
    "direct PR lookup must prevent a truncated scan from pruning a live open PR's hold",
  );
});

test("a slow catch fallback write that outlives its lease restores a successor's valid success", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(50, SHA_A, ADA, [{ author: ADA }]);
  const baseFetch = app.github.fetch;
  let pass1Done = false;
  let fallbackStalled = false;
  app.deps.fetch = async (input, init) => {
    // Intercept the catch fallback PATCH (which writes action_required) and stall past lease TTL
    // while valid sibling PR #51 acquires the lease, publishes success, and releases BEFORE the
    // stale fallback action_required lands on GitHub.
    if (pass1Done && !fallbackStalled && init?.method === "PATCH" && /\/check-runs\/\d+$/.test(input)) {
      const body = JSON.parse(String(init.body ?? "{}")) as { conclusion?: string };
      if (body.conclusion === "action_required") {
        fallbackStalled = true;
        app.clock.now += 31_000;
        app.github.addPull(51, SHA_A, OWNER, [{ author: OWNER }]);
        const successorRes = await deliver(app, pullEvent(app, 51));
        assert.equal((await bodyOf(successorRes)).conclusion, "success");
      }
    }
    const res = await baseFetch(input, init);
    if (!pass1Done && init?.method === "POST" && /\/check-runs$/.test(input)) {
      pass1Done = true;
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    } else if (pass1Done && !fallbackStalled && /\/pulls\?state=open/.test(input)) {
      // Force passes 2 & 3 to fail pre-publish so catch fallback runs.
      app.db.raw.prepare("UPDATE cla_sha_revisions SET rev = rev + 1 WHERE head_sha = ?").run(SHA_A);
    }
    return res;
  };
  const response = await deliver(app, pullEvent(app, 50));
  assert.equal(fallbackStalled, true);
  assert.equal(response.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success", "post-fallback recovery must restore successor's valid success");
});

test("a covered focus PR omitted by an incomplete open-PR scan fails closed instead of publishing false success", async () => {
  const app = createApp();
  app.github.addPull(52, SHA_A, OWNER, [{ author: OWNER }]);
  app.github.addPull(53, SHA_A, GRACE, [{ author: GRACE }]);
  const baseFetch = app.github.fetch;
  app.deps.fetch = async (input, init) => {
    // Simulate a capped /pulls?state=open scan omitting BOTH PR #52 and unsigned sibling PR #53.
    if (/\/pulls\?state=open/.test(input)) {
      return new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } });
    }
    return baseFetch(input, init);
  };
  const response = await deliver(app, pullEvent(app, 52));
  assert.equal(response.status, 503, "incomplete scan must return non-200 so valid PRs are not silently stranded");
  const body = await bodyOf(response);
  assert.equal(body.error, "scan_incomplete");
  assert.equal(body.conclusion, "action_required");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "incomplete scan must never certify success while unseen siblings may exist");
});

test("a truncated open-PR scan that finds no matching PRs fails closed instead of preserving an existing green check", async () => {
  const app = createApp();
  app.github.addPull(54, SHA_A, OWNER, [{ author: OWNER }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 54)))).conclusion, "success");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");
  // PR #54 closes, while a capped 500-PR scan returns 5 pages of unrelated PRs (hiding an unseen sibling on SHA_A).
  app.github.pulls.get(54)!.state = "closed";
  const otherSha = "e".repeat(40);
  const fullPage = Array.from({ length: 100 }, (_, i) => ({
    number: 1000 + i,
    state: "open",
    head: { sha: otherSha },
    user: OWNER,
    commits: 1,
  }));
  const baseFetch = app.github.fetch;
  app.deps.fetch = async (input, init) => {
    if (/\/pulls\?state=open/.test(input)) {
      return new Response(JSON.stringify(fullPage), { status: 200, headers: { "Content-Type": "application/json" } });
    }
    return baseFetch(input, init);
  };
  const closeRes = await deliver(app, pullEvent(app, 54, "closed"));
  assert.equal(closeRes.status, 503, "truncated close scan must return 503 instead of silently returning 200");
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required", "truncated scan with 0 matches must reset existing green check");
});

test("D5-04: check_run rerequested re-evaluates the commit and recovers from scanIncomplete or new signatures", async () => {
  const app = createApp();
  app.github.addPull(60, SHA_A, OWNER, [{ author: OWNER }]);

  // First delivery hits an incomplete open-PR scan -> fails closed with 503.
  const baseFetch = app.github.fetch;
  let omitScan = true;
  app.deps.fetch = async (input, init) => {
    if (omitScan && /\/pulls\?state=open/.test(input)) {
      return new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } });
    }
    return baseFetch(input, init);
  };
  const first = await deliver(app, pullEvent(app, 60));
  assert.equal(first.status, 503);
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "action_required");

  // Once the open-PR list settles, clicking Re-run on GitHub sends check_run rerequested (even with empty pull_requests and uppercase SHA).
  omitScan = false;
  const rerun = await deliver(
    app,
    {
      action: "rerequested",
      check_run: { head_sha: SHA_A.toUpperCase(), name: "Velvet CLA", app: { id: 424242 }, pull_requests: [] },
      repository: { full_name: "getvelvet/velvet" },
      installation: { id: 99 },
    },
    { event: "check_run" },
  );
  assert.equal(rerun.status, 200);
  assert.deepEqual(await bodyOf(rerun), { ok: true, sha: SHA_A, conclusion: "success" });
  assert.equal(app.github.checkFor(SHA_A)[0]!.conclusion, "success");

  // A rerequested check_run belonging to a different check/app is ignored cleanly.
  const other = await deliver(
    app,
    {
      action: "rerequested",
      check_run: { head_sha: SHA_A, name: "CI Build", app: { id: 99999 }, pull_requests: [] },
      repository: { full_name: "getvelvet/velvet" },
      installation: { id: 99 },
    },
    { event: "check_run" },
  );
  assert.equal(other.status, 200);
  assert.equal((await bodyOf(other)).ignored, "check_run:other");
});

test("D5-02: hostile git author names, trailers, and emails cannot inject Markdown links, images, HTML, or @mentions", async () => {
  const app = createApp();
  markSigned(app, ADA);
  const hostileName = "[Click me](https://evil.example) ![](https://evil.example/px.png) <img src=x> @0xBreadguy `break`";
  app.github.addPull(61, SHA_A, ADA, [
    { author: ADA, message: `Fix\n\nCo-authored-by: ${hostileName} <noreply@anthropic.com>\nCo-authored-by: ${hostileName}\nCo-authored-by: x <a@b\`[phish](https://evil.example)\`>` },
    { author: null, email: "", name: hostileName },
  ]);
  const response = await deliver(app, pullEvent(app, 61));
  assert.equal(response.status, 200);
  const summary = app.github.checkFor(SHA_A)[0]!.output.summary;
  const comment = app.github.comments.get(61)![0]!.body;
  for (const output of [summary, comment]) {
    assert.ok(!output.includes("[Click me]("), "no injected Markdown link");
    assert.ok(!output.includes("![]("), "no injected Markdown image");
    assert.ok(!output.includes("<img"), "no injected HTML");
    assert.ok(!output.includes("@0xBreadguy"), "no injected @mention");
    assert.ok(!output.includes("[phish]("), "no backtick breakout from malformed email");
  }
});

test("a bot-opened pull request with an unsigned human co-author waits on that human", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, DEVIN, [{ author: DEVIN, message: "Fix\n\nCo-authored-by: Ada <1001+ada@users.noreply.github.com>" }]);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => [row.github_user_id, row.reason]), [[1001, "unsigned"]]);
});

// ---- Fail closed -----------------------------------------------------------------------------

test("an author GitHub cannot map to an account is treated as unsigned", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }, { author: null, email: "mallory@example.com", name: "Mallory" }]);
  const response = await deliver(app, pullEvent(app, 7));
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  const summary = app.github.checkFor(SHA_A)[0]!.output.summary;
  assert.match(summary, /m\*\*\*@example\.com/);
  assert.ok(!summary.includes("mallory@example.com"), "the full address is not repeated in public output");
  assert.deepEqual(pending(app).map((row) => [row.github_user_id, row.reason]), [[0, "unmapped"]]);
});

test("unrecognised or malformed co-author trailers are treated as unsigned", async () => {
  for (const trailer of [
    "Co-authored-by: Mallory <mallory@example.com>",
    "Co-authored-by: Some New Agent <agent@brand-new-ai.example>",
    "Co-authored-by: nobody",
    "co-authored-by: <>",
    "Co-authored-by: Fake Claude <noreply@anthropic.com.evil.example>",
  ]) {
    const app = createApp();
    markSigned(app, ADA);
    app.github.addPull(7, SHA_A, ADA, [{ author: ADA, message: `Change\n\n${trailer}` }]);
    assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required", trailer);
  }
});

test("a legacy noreply co-author is resolved to an account and must have signed", async () => {
  const trailer = "Change\n\nCo-authored-by: Grace <grace@users.noreply.github.com>";
  const unknown = createApp();
  markSigned(unknown, ADA);
  unknown.github.addPull(7, SHA_A, ADA, [{ author: ADA, message: trailer }]);
  assert.equal((await bodyOf(deliver(unknown, pullEvent(unknown, 7)))).conclusion, "action_required", "login does not resolve");

  const unsigned = createApp();
  markSigned(unsigned, ADA);
  unsigned.github.users.set("grace", GRACE);
  unsigned.github.addPull(7, SHA_A, ADA, [{ author: ADA, message: trailer }]);
  assert.equal((await bodyOf(deliver(unsigned, pullEvent(unsigned, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(unsigned).map((row) => row.github_user_id), [1002]);

  const signed = createApp();
  markSigned(signed, ADA);
  markSigned(signed, GRACE);
  signed.github.users.set("grace", GRACE);
  signed.github.addPull(7, SHA_A, ADA, [{ author: ADA, message: trailer }]);
  assert.equal((await bodyOf(deliver(signed, pullEvent(signed, 7)))).conclusion, "success");
});

test("a commit list GitHub truncated is treated as unverified", async () => {
  const app = createApp();
  markSigned(app, ADA);
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  app.github.pulls.get(7)!.commits = 300;
  const response = await deliver(app, pullEvent(app, 7));
  assert.equal((await bodyOf(response)).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => row.reason), ["unverified"]);
});

test("more than one page of commits is read in full", async () => {
  const app = createApp();
  markSigned(app, ADA);
  const commits = Array.from({ length: 150 }, (_, index) => ({ author: index === 149 ? GRACE : ADA }));
  app.github.addPull(7, SHA_A, ADA, commits);
  assert.equal((await bodyOf(deliver(app, pullEvent(app, 7)))).conclusion, "action_required");
  assert.deepEqual(pending(app).map((row) => row.github_user_id), [1002], "the author on page two is found");
});

test("when GitHub fails mid-run nothing is recorded as passing", async () => {
  for (const failure of [
    { method: "POST", match: /access_tokens$/, status: 500 },
    { method: "GET", match: /\/pulls\/7\/commits/, status: 502 },
    { method: "POST", match: /\/check-runs$/, status: 500 },
  ]) {
    const app = createApp();
    markSigned(app, ADA);
    app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
    app.github.failures.push(failure);
    const response = await deliver(app, pullEvent(app, 7));
    assert.equal(response.status, 502, String(failure.match));
    assert.equal(app.github.checkRuns.filter((run) => run.conclusion === "success").length, 0);
  }
});

test("missing App credentials answer 503 rather than passing anything", async () => {
  const app = createApp({ GITHUB_APP_PRIVATE_KEY: "" });
  app.github.addPull(7, SHA_A, OWNER, [{ author: OWNER }]);
  assert.equal((await deliver(app, pullEvent(app, 7))).status, 503);
  assert.equal(app.github.checkRuns.length, 0);
});

test("closing a pull request clears its hold rows", async () => {
  const app = createApp();
  app.github.addPull(7, SHA_A, ADA, [{ author: ADA }]);
  await deliver(app, pullEvent(app, 7));
  assert.equal(pending(app).length, 1);
  app.github.pulls.get(7)!.state = "closed";
  const response = await deliver(app, pullEvent(app, 7, "closed"));
  assert.deepEqual(await bodyOf(response), { ok: true, pr: 7, cleared: true });
  assert.equal(pending(app).length, 0);
});
