// /cla, the GitHub sign-in round trip, the signing endpoint, and the GitHub webhook.

import { constantTimeEqual, hexDecode, hexEncode, hmacSha256, hmacVerify, randomToken, signToken, verifyToken, type TokenClaims } from "../crypto.ts";
import { bumpShaRevisionsForUser, getSignature, insertSignature } from "../db.ts";
import { repoOf, repoUrl, siteOrigin, type Deps, type Env } from "../env.ts";
import { CHECK_NAME, createInstallationToken, fetchOAuthUser, GitHubApi, GitHubError, parsePull } from "../github.ts";
import { clearCookie, clientIp, field, htmlResponse, jsonResponse, parseCookies, parsePrNumber, readBody, redirect, sameOrigin, setCookie, wantsJson } from "../http.ts";
import { isClaError, renderCla, type ClaError } from "../pages/cla.ts";
import { verifyTurnstile } from "../turnstile.ts";
import { claVersion, evaluateAndPublish, onPullClosed, recheckPendingFor, recheckSha, ScanIncompleteError } from "./service.ts";
import { CLA_MARKDOWN, CLA_SOURCE } from "./text.ts";

const STATE_COOKIE = "__Host-velvet_cla_state";
const SESSION_COOKIE = "__Host-velvet_cla_session";
const STATE_TTL_SECONDS = 600;
const SESSION_TTL_SECONDS = 900;
const WEBHOOK_MAX_BYTES = 1024 * 1024;
const HANDLED_ACTIONS = new Set(["opened", "synchronize", "reopened"]);

interface StateClaims extends TokenClaims {
  typ: "cla-state";
  nonce: string;
  pr: number | null;
}

interface SessionClaims extends TokenClaims {
  typ: "cla-session";
  id: number;
  login: string;
  /** Random per-session value the CSRF token is derived from. */
  sid: string;
}

function signingReady(env: Env): boolean {
  return Boolean(
    env.SESSION_SECRET &&
      env.GITHUB_OAUTH_CLIENT_ID &&
      env.GITHUB_OAUTH_CLIENT_SECRET &&
      env.TURNSTILE_SECRET_KEY &&
      env.TURNSTILE_SITE_KEY,
  );
}

async function readSession(request: Request, env: Env, deps: Deps): Promise<SessionClaims | null> {
  if (!env.SESSION_SECRET) return null;
  const claims = await verifyToken<SessionClaims>(env.SESSION_SECRET, parseCookies(request).get(SESSION_COOKIE), "cla-session", deps.now());
  if (!claims || !Number.isSafeInteger(claims.id) || claims.id <= 0 || typeof claims.login !== "string" || typeof claims.sid !== "string") return null;
  return claims;
}

async function csrfToken(secret: string, session: SessionClaims): Promise<string> {
  return hexEncode(await hmacSha256(secret, `cla-csrf:${session.sid}:${session.id}`));
}

function claLocation(pr: number | null, error?: ClaError): string {
  const params = new URLSearchParams();
  if (pr !== null) params.set("pr", String(pr));
  if (error) params.set("error", error);
  const query = params.toString();
  return `/cla${query ? `?${query}` : ""}#sign`;
}

// ---- GET /cla ----------------------------------------------------------------------------

export async function handleClaPage(request: Request, env: Env, deps: Deps): Promise<Response> {
  const url = new URL(request.url);
  const pr = parsePrNumber(url.searchParams.get("pr"));
  const errorParam = url.searchParams.get("error");
  const session = await readSession(request, env, deps);
  const version = claVersion(env);
  let signature: { login: string; signedAt: string } | null = null;
  if (session) {
    const row = await getSignature(env.DB, session.id, version);
    if (row) signature = { login: session.login, signedAt: row.signed_at };
  }
  const repo = repoOf(env);
  const body = renderCla({
    origin: siteOrigin(env, request),
    repoUrl: repoUrl(env),
    repoSlug: `${repo.owner}/${repo.name}`,
    markdown: CLA_MARKDOWN,
    version,
    sourcePath: CLA_SOURCE,
    sourceUrl: `${repoUrl(env)}/blob/master/${CLA_SOURCE}`,
    pr,
    session: session ? { id: session.id, login: session.login } : null,
    signature,
    csrfToken: session && env.SESSION_SECRET ? await csrfToken(env.SESSION_SECRET, session) : null,
    turnstileSiteKey: env.TURNSTILE_SITE_KEY?.trim() || null,
    ready: signingReady(env),
    error: isClaError(errorParam) ? errorParam : null,
  });
  return htmlResponse(body);
}

// ---- GET /api/cla/oauth/start ------------------------------------------------------------

export async function handleOAuthStart(request: Request, env: Env, deps: Deps): Promise<Response> {
  const url = new URL(request.url);
  const rawPr = url.searchParams.get("pr");
  const pr = parsePrNumber(rawPr);
  // A malformed pr is rejected outright rather than carried into a signed cookie or a redirect.
  if (rawPr !== null && pr === null) return jsonResponse({ ok: false, error: "invalid_pr" }, { status: 400 });
  if (!signingReady(env)) return redirect(claLocation(pr, "config"));

  const nonce = randomToken(32);
  const state = await signToken<StateClaims>(env.SESSION_SECRET!, {
    typ: "cla-state",
    exp: Math.floor(deps.now() / 1000) + STATE_TTL_SECONDS,
    nonce,
    pr,
  });
  const authorize = new URL("https://github.com/login/oauth/authorize");
  // Uses the dedicated OAuth App (zero repo permissions), never the write-capable GitHub App.
  authorize.searchParams.set("client_id", env.GITHUB_OAUTH_CLIENT_ID!);
  authorize.searchParams.set("redirect_uri", `${siteOrigin(env, request)}/api/cla/oauth/callback`);
  // Identity only. No repository scope is ever requested.
  authorize.searchParams.set("scope", "read:user");
  authorize.searchParams.set("state", nonce);
  authorize.searchParams.set("allow_signup", "true");

  const headers = new Headers();
  setCookie(headers, STATE_COOKIE, state, STATE_TTL_SECONDS);
  return redirect(authorize.toString(), 302, headers);
}

// ---- GET /api/cla/oauth/callback ---------------------------------------------------------

export async function handleOAuthCallback(request: Request, env: Env, deps: Deps): Promise<Response> {
  const url = new URL(request.url);
  const headers = new Headers();
  // The state cookie is single use, whatever happens next.
  clearCookie(headers, STATE_COOKIE);
  if (!signingReady(env)) return redirect(claLocation(null, "config"), 302, headers);

  const state = await verifyToken<StateClaims>(env.SESSION_SECRET!, parseCookies(request).get(STATE_COOKIE), "cla-state", deps.now());
  const returned = url.searchParams.get("state") ?? "";
  if (!state || typeof state.nonce !== "string" || !constantTimeEqual(state.nonce, returned)) {
    return redirect(claLocation(null, "state"), 302, headers);
  }
  const pr = typeof state.pr === "number" ? parsePrNumber(String(state.pr)) : null;
  if (url.searchParams.has("error")) return redirect(claLocation(pr, "denied"), 302, headers);

  const code = url.searchParams.get("code") ?? "";
  if (!/^[A-Za-z0-9_-]{1,256}$/.test(code)) return redirect(claLocation(pr, "github"), 302, headers);

  const user = await fetchOAuthUser(deps, env, code, `${siteOrigin(env, request)}/api/cla/oauth/callback`);
  if (!user) return redirect(claLocation(pr, "github"), 302, headers);

  const session = await signToken<SessionClaims>(env.SESSION_SECRET!, {
    typ: "cla-session",
    exp: Math.floor(deps.now() / 1000) + SESSION_TTL_SECONDS,
    id: user.id,
    login: user.login,
    sid: randomToken(16),
  });
  setCookie(headers, SESSION_COOKIE, session, SESSION_TTL_SECONDS);
  return redirect(claLocation(pr), 302, headers);
}

// ---- POST /api/cla/signout ---------------------------------------------------------------

export async function handleSignOut(request: Request, env: Env): Promise<Response> {
  if (!sameOrigin(request, siteOrigin(env, request))) return jsonResponse({ ok: false, error: "bad_origin" }, { status: 403 });
  const headers = new Headers();
  clearCookie(headers, SESSION_COOKIE);
  return redirect("/cla", 303, headers);
}

// ---- POST /api/cla/sign ------------------------------------------------------------------

export async function handleSign(request: Request, env: Env, deps: Deps): Promise<Response> {
  const json = wantsJson(request);
  const fail = (error: ClaError, status: number, pr: number | null) =>
    json ? jsonResponse({ ok: false, error }, { status }) : redirect(claLocation(pr, error), 303);

  const origin = siteOrigin(env, request);
  if (!sameOrigin(request, origin)) return fail("csrf", 403, null);
  if (!signingReady(env)) return fail("config", 503, null);

  const fields = await readBody(request);
  if (!fields) return fail("csrf", 400, null);
  const pr = parsePrNumber(field(fields, "pr"));

  const session = await readSession(request, env, deps);
  if (!session) return fail("session", 401, pr);

  const expectedCsrf = await csrfToken(env.SESSION_SECRET!, session);
  if (!constantTimeEqual(expectedCsrf, field(fields, "csrf") ?? "")) return fail("csrf", 403, pr);

  // The confirmation is the signature. Without the box ticked nothing is recorded.
  if (field(fields, "agree") !== "yes") return fail("confirm", 400, pr);

  // Bind consent to the exact agreement text the signer loaded.
  const version = claVersion(env);
  const submittedVersion = field(fields, "cla_version_sha") ?? "";
  if (!constantTimeEqual(submittedVersion, version)) return fail("version_changed", 409, pr);

  const ip = clientIp(request);
  if (!(await verifyTurnstile(deps, env.TURNSTILE_SECRET_KEY!, field(fields, "cf-turnstile-response"), ip, "cla-sign"))) {
    return fail("turnstile", 403, pr);
  }

  const signedAt = new Date(deps.now()).toISOString();
  const salt = env.IP_HASH_SALT || env.SESSION_SECRET!;
  const ipHash = ip === "unknown" ? null : hexEncode(await hmacSha256(salt, `cla-ip:${ip}`));
  const created = await insertSignature(env.DB, { userId: session.id, login: session.login, version, signedAt, prNumber: pr, ipHash });
  // Fence any in-flight webhook evaluating this signer's held commits before rechecking them.
  await bumpShaRevisionsForUser(env.DB, session.id);

  // The signature is stored. Flipping the held checks is best effort and reported, never required.
  const rechecked = await recheckPendingFor(env, deps, session.id, origin);

  if (json) {
    const stored = await getSignature(env.DB, session.id, version);
    return jsonResponse({
      ok: true,
      created,
      github_login: session.login,
      cla_version_sha: version,
      signed_at: stored?.signed_at ?? signedAt,
      pull_requests: rechecked,
    });
  }
  return redirect(claLocation(pr), 303);
}

// ---- POST /api/github/webhook ------------------------------------------------------------

export async function handleWebhook(request: Request, env: Env, deps: Deps): Promise<Response> {
  if (!env.GITHUB_WEBHOOK_SECRET) return jsonResponse({ ok: false, error: "webhook_not_configured" }, { status: 503 });

  const declared = Number(request.headers.get("Content-Length") ?? "0");
  if (declared > WEBHOOK_MAX_BYTES) return jsonResponse({ ok: false, error: "payload_too_large" }, { status: 413 });
  const raw = new Uint8Array(await request.arrayBuffer());
  if (raw.byteLength > WEBHOOK_MAX_BYTES) return jsonResponse({ ok: false, error: "payload_too_large" }, { status: 413 });

  // Authenticate the raw bytes before parsing or acting on anything in them.
  const header = /^sha256=([0-9a-f]{64})$/.exec(request.headers.get("X-Hub-Signature-256") ?? "");
  const signature = header ? hexDecode(header[1]!) : null;
  if (!signature || !(await hmacVerify(env.GITHUB_WEBHOOK_SECRET, raw, signature))) {
    return jsonResponse({ ok: false, error: "invalid_signature" }, { status: 401 });
  }

  const event = request.headers.get("X-GitHub-Event") ?? "";
  if (event === "ping") return jsonResponse({ ok: true, pong: true });
  if (event !== "pull_request" && event !== "check_run") {
    return jsonResponse({ ok: true, ignored: `event:${event || "none"}` });
  }

  let payload: {
    action?: unknown;
    before?: unknown;
    pull_request?: unknown;
    check_run?: {
      head_sha?: unknown;
      name?: unknown;
      app?: { id?: unknown };
      pull_requests?: unknown;
    };
    repository?: { full_name?: unknown };
    installation?: { id?: unknown };
  };
  try {
    payload = JSON.parse(new TextDecoder().decode(raw));
  } catch {
    return jsonResponse({ ok: false, error: "invalid_json" }, { status: 400 });
  }
  if (typeof payload !== "object" || payload === null) return jsonResponse({ ok: false, error: "invalid_json" }, { status: 400 });

  const repo = repoOf(env);
  const fullName = typeof payload.repository?.full_name === "string" ? payload.repository.full_name : "";
  if (fullName.toLowerCase() !== `${repo.owner}/${repo.name}`.toLowerCase()) {
    return jsonResponse({ ok: true, ignored: "repository" });
  }

  const action = typeof payload.action === "string" ? payload.action : "";
  const installationId = payload.installation?.id;

  if (event === "check_run") {
    if (action !== "rerequested") return jsonResponse({ ok: true, ignored: `action:${action || "none"}` });
    const run = payload.check_run;
    const rawHeadSha = typeof run?.head_sha === "string" ? run.head_sha : "";
    if (!/^[0-9a-f]{40,64}$/i.test(rawHeadSha) || typeof installationId !== "number" || !Number.isSafeInteger(installationId) || installationId <= 0) {
      return jsonResponse({ ok: false, error: "invalid_payload" }, { status: 400 });
    }
    const headSha = rawHeadSha.toLowerCase();
    if (typeof run?.name === "string" && run.name !== "" && run.name !== CHECK_NAME) {
      return jsonResponse({ ok: true, ignored: "check_run:other" });
    }
    if (env.GITHUB_APP_ID && run?.app?.id !== undefined && run.app.id !== null && String(run.app.id) !== env.GITHUB_APP_ID) {
      return jsonResponse({ ok: true, ignored: "check_run:other" });
    }
    let focusPr: number | null = null;
    if (Array.isArray(run?.pull_requests)) {
      for (const item of run.pull_requests) {
        if (!item || typeof item !== "object") continue;
        const entry = item as { number?: unknown; head?: { sha?: unknown } };
        if (typeof entry.number === "number" && Number.isSafeInteger(entry.number) && entry.number > 0) {
          if (typeof entry.head?.sha === "string" && entry.head.sha.toLowerCase() === headSha) {
            focusPr = entry.number;
            break;
          }
          if (focusPr === null) focusPr = entry.number;
        }
      }
    }
    try {
      const token = await createInstallationToken(deps, env, repo, installationId);
      const api = new GitHubApi(deps, repo, token);
      const result = await recheckSha(env, deps, api, headSha, focusPr, installationId, siteOrigin(env, request));
      return jsonResponse({ ok: true, sha: result.headSha, conclusion: result.conclusion });
    } catch (error) {
      if (error instanceof ScanIncompleteError) {
        return jsonResponse({ ok: false, error: "scan_incomplete", conclusion: "action_required" }, { status: 503 });
      }
      const status = error instanceof GitHubError && error.status === 503 ? 503 : 502;
      return jsonResponse({ ok: false, error: "github_unavailable" }, { status });
    }
  }

  const pull = parsePull(payload.pull_request);
  if (action === "closed" && pull) {
    if (typeof installationId === "number" && Number.isSafeInteger(installationId) && installationId > 0 && env.GITHUB_APP_ID && env.GITHUB_APP_PRIVATE_KEY) {
      try {
        const token = await createInstallationToken(deps, env, repo, installationId);
        const api = new GitHubApi(deps, repo, token);
        await onPullClosed(env, deps, api, pull, installationId, siteOrigin(env, request));
      } catch (error) {
        if (error instanceof ScanIncompleteError) {
          return jsonResponse({ ok: false, error: "scan_incomplete", conclusion: "action_required" }, { status: 503 });
        }
        if (error instanceof GitHubError && error.status === 503) {
          return jsonResponse({ ok: false, error: "github_retry" }, { status: 503 });
        }
        return jsonResponse({ ok: false, error: "github_error" }, { status: 502 });
      }
      return jsonResponse({ ok: true, pr: pull.number, cleared: true });
    }
    return jsonResponse({ ok: false, error: "not_configured" }, { status: 503 });
  }
  if (!HANDLED_ACTIONS.has(action)) return jsonResponse({ ok: true, ignored: `action:${action || "none"}` });

  if (!pull || typeof installationId !== "number" || !Number.isSafeInteger(installationId) || installationId <= 0) {
    return jsonResponse({ ok: false, error: "invalid_payload" }, { status: 400 });
  }

  const beforeSha =
    action === "synchronize" && typeof payload.before === "string" && /^[0-9a-f]{40}$/i.test(payload.before)
      ? payload.before
      : null;

  try {
    const token = await createInstallationToken(deps, env, repo, installationId);
    const api = new GitHubApi(deps, repo, token);
    const result = await evaluateAndPublish(env, deps, api, pull, installationId, siteOrigin(env, request), beforeSha);
    return jsonResponse({ ok: true, pr: result.pr, conclusion: result.conclusion });
  } catch (error) {
    if (error instanceof ScanIncompleteError) {
      return jsonResponse({ ok: false, error: "scan_incomplete", conclusion: "action_required" }, { status: 503 });
    }
    // No check run was written as passing. GitHub shows the delivery as failed and it can be redelivered.
    const status = error instanceof GitHubError && error.status === 503 ? 503 : 502;
    return jsonResponse({ ok: false, error: "github_unavailable" }, { status });
  }
}
