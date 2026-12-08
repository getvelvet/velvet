// Offline test harness: an in-memory SQLite database behind the D1 interface (running the real
// migration), and a fake GitHub + Turnstile that fails any request it does not recognise.

import { createHmac, generateKeyPairSync, verify as verifySignature, type KeyObject } from "node:crypto";
import { readdirSync, readFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import type { D1Like, D1Statement, Deps, Env } from "../src/env.ts";
import { handleRequest } from "../src/index.ts";

export const ORIGIN = "https://getvelvet.tv";
export const APP_ID = "424242";
export const WEBHOOK_SECRET = "test-webhook-secret";
export const SESSION_SECRET = "test-session-secret-0123456789abcdef";
export const TURNSTILE_CLA_OK = "turnstile-pass-token";
export const TURNSTILE_PROBE_OK = "turnstile-probe-token";
export const TURNSTILE_NO_ACTION = "turnstile-no-action";
export const TURNSTILE_OK = TURNSTILE_CLA_OK;
export const START = Date.parse("2026-12-02T10:00:00Z");

const keyPair = generateKeyPairSync("rsa", { modulusLength: 2048 });
export const PRIVATE_KEY_PKCS8 = keyPair.privateKey.export({ type: "pkcs8", format: "pem" }).toString();
export const PRIVATE_KEY_PKCS1 = keyPair.privateKey.export({ type: "pkcs1", format: "pem" }).toString();
export const PUBLIC_KEY: KeyObject = keyPair.publicKey;

type SqlValue = null | number | bigint | string | Uint8Array;

function toSql(value: unknown): SqlValue {
  if (value === undefined || value === null) return null;
  if (typeof value === "boolean") return value ? 1 : 0;
  return value as SqlValue;
}

export interface TestDb extends D1Like {
  raw: DatabaseSync;
  rows<T = Record<string, unknown>>(sql: string, ...params: SqlValue[]): T[];
}

export function createDb(): TestDb {
  const raw = new DatabaseSync(":memory:");
  const migrationsDir = new URL("../migrations/", import.meta.url);
  for (const file of readdirSync(migrationsDir).filter((name) => name.endsWith(".sql")).sort()) {
    raw.exec(readFileSync(new URL(file, migrationsDir), "utf8"));
  }
  const statement = (sql: string, params: SqlValue[]): D1Statement & { execute(): void } => ({
    bind: (...values: unknown[]) => statement(sql, values.map(toSql)),
    first: async <T>() => (raw.prepare(sql).get(...params) as T | undefined) ?? null,
    all: async <T>() => ({ results: raw.prepare(sql).all(...params) as T[] }),
    run: async () => {
      const result = raw.prepare(sql).run(...params);
      const changes = Number(result.changes ?? 0);
      return { meta: { changes }, changes };
    },
    execute: () => void raw.prepare(sql).run(...params),
  });
  return {
    raw,
    prepare: (sql) => statement(sql, []),
    batch: async (statements) => {
      raw.exec("BEGIN");
      try {
        for (const entry of statements) (entry as ReturnType<typeof statement>).execute();
        raw.exec("COMMIT");
      } catch (error) {
        raw.exec("ROLLBACK");
        throw error;
      }
      return [];
    },
    // Copied into plain objects so deepEqual compares them against object literals.
    rows: <T>(sql: string, ...params: SqlValue[]) => raw.prepare(sql).all(...params).map((row) => ({ ...row })) as T[],
  };
}

export interface GhUserJson {
  id: number;
  login: string;
  type: string;
}

export function user(id: number, login: string, type = "User"): GhUserJson {
  return { id, login, type };
}

export interface CommitSpec {
  author?: GhUserJson | null;
  email?: string;
  name?: string;
  message?: string;
}

interface Call {
  method: string;
  url: string;
  body: unknown;
  authorization: string | null;
}

interface CheckRun {
  id: number;
  name: string;
  head_sha: string;
  conclusion: string;
  details_url: string;
  output: { title: string; summary: string };
  app: { id: number };
  patches: number;
}

interface Comment {
  id: number;
  body: string;
  performed_via_github_app: { id: number } | null;
  user: GhUserJson;
}

function json(data: unknown, status = 200): Response {
  return new Response(JSON.stringify(data), { status, headers: { "Content-Type": "application/json" } });
}

export class FakeGitHub {
  calls: Call[] = [];
  pulls = new Map<number, { number: number; state: string; head: { sha: string }; user: GhUserJson; commits: number }>();
  commits = new Map<number, unknown[]>();
  users = new Map<string, GhUserJson>();
  checkRuns: CheckRun[] = [];
  comments = new Map<number, Comment[]>();
  oauthCodes = new Map<string, string>();
  oauthUsers = new Map<string, GhUserJson>();
  /** Requests matching these fail once with the given status. */
  failures: { method: string; match: RegExp; status: number }[] = [];
  turnstileCalls: URLSearchParams[] = [];
  jwtClaims: { iss: string; iat: number; exp: number }[] = [];
  tokenRequests: unknown[] = [];
  private nextId = 1000;

  addPull(number: number, sha: string, opener: GhUserJson, commits: CommitSpec[], state = "open"): void {
    this.pulls.set(number, { number, state, head: { sha }, user: opener, commits: commits.length });
    this.commits.set(
      number,
      commits.map((spec, index) => ({
        sha: index === commits.length - 1 ? sha : `${index}`.padStart(40, "c"),
        author: spec.author ?? null,
        commit: {
          author: { name: spec.name ?? spec.author?.login ?? "Someone", email: spec.email ?? `${spec.author?.id ?? 0}+x@users.noreply.github.com` },
          message: spec.message ?? "Change",
        },
      })),
    );
  }

  callsTo(method: string, match: RegExp): Call[] {
    return this.calls.filter((call) => call.method === method && match.test(call.url));
  }

  checkFor(sha: string): CheckRun[] {
    return this.checkRuns.filter((run) => run.head_sha === sha);
  }

  fetch = async (input: string, init?: RequestInit): Promise<Response> => {
    const method = (init?.method ?? "GET").toUpperCase();
    const url = new URL(input);
    const headers = new Headers(init?.headers);
    const rawBody = typeof init?.body === "string" ? init.body : "";
    let body: unknown = rawBody;
    if (headers.get("Content-Type")?.includes("application/json") && rawBody) body = JSON.parse(rawBody);
    this.calls.push({ method, url: input, body, authorization: headers.get("Authorization") });

    const failure = this.failures.findIndex((entry) => entry.method === method && entry.match.test(input));
    if (failure !== -1) {
      const [entry] = this.failures.splice(failure, 1);
      return json({ message: "injected failure" }, entry!.status);
    }

    if (url.host === "challenges.cloudflare.com" && url.pathname === "/turnstile/v0/siteverify") {
      const params = new URLSearchParams(rawBody);
      this.turnstileCalls.push(params);
      const secretOk = params.get("secret") === "turnstile-secret";
      const token = params.get("response");
      if (secretOk && token === TURNSTILE_CLA_OK) return json({ success: true, action: "cla-sign" });
      if (secretOk && token === TURNSTILE_PROBE_OK) return json({ success: true, action: "probe" });
      if (secretOk && token === TURNSTILE_NO_ACTION) return json({ success: true });
      return json({ success: false });
    }

    if (url.host === "github.com" && url.pathname === "/login/oauth/access_token") {
      const request = body as { code: string; client_secret: string };
      const token = request.client_secret === "oauth-client-secret" ? this.oauthCodes.get(request.code) : undefined;
      return json(token ? { access_token: token, token_type: "bearer" } : { error: "bad_verification_code" });
    }

    if (url.host !== "api.github.com") throw new Error(`unexpected outbound request: ${method} ${input}`);
    const path = url.pathname;

    if (path === "/user") {
      const found = this.oauthUsers.get((headers.get("Authorization") ?? "").replace("Bearer ", ""));
      return found ? json(found) : json({ message: "Bad credentials" }, 401);
    }

    const installation = /^\/app\/installations\/(\d+)\/access_tokens$/.exec(path);
    if (installation && method === "POST") {
      const jwt = (headers.get("Authorization") ?? "").replace("Bearer ", "");
      const [head, payload, signature] = jwt.split(".");
      const valid =
        head !== undefined &&
        payload !== undefined &&
        signature !== undefined &&
        JSON.parse(Buffer.from(head, "base64url").toString()).alg === "RS256" &&
        verifySignature("RSA-SHA256", Buffer.from(`${head}.${payload}`), PUBLIC_KEY, Buffer.from(signature, "base64url"));
      if (!valid) return json({ message: "bad jwt" }, 401);
      this.jwtClaims.push(JSON.parse(Buffer.from(payload!, "base64url").toString()));
      this.tokenRequests.push(body);
      return json({ token: `installation-token-${installation[1]}` }, 201);
    }

    if (!(headers.get("Authorization") ?? "").startsWith("Bearer installation-token-")) return json({ message: "Bad credentials" }, 401);

    const userLookup = /^\/users\/([^/]+)$/.exec(path);
    if (userLookup && method === "GET") {
      const found = this.users.get(decodeURIComponent(userLookup[1]!).toLowerCase());
      return found ? json(found) : json({ message: "Not Found" }, 404);
    }

    const repo = /^\/repos\/getvelvet\/velvet(\/.*)$/.exec(path);
    if (!repo) throw new Error(`unexpected GitHub request: ${method} ${input}`);
    const rest = repo[1]!;
    let match: RegExpExecArray | null;

    if (rest === "/pulls" && method === "GET") {
      const state = url.searchParams.get("state") ?? "open";
      const page = Number(url.searchParams.get("page") ?? "1");
      const matching = [...this.pulls.values()].filter((p) => state === "all" || p.state === state);
      return json(matching.slice((page - 1) * 100, page * 100));
    }
    if ((match = /^\/pulls\/(\d+)$/.exec(rest)) && method === "GET") {
      const pull = this.pulls.get(Number(match[1]));
      return pull ? json(pull) : json({ message: "Not Found" }, 404);
    }
    if ((match = /^\/pulls\/(\d+)\/commits$/.exec(rest)) && method === "GET") {
      const all = this.commits.get(Number(match[1])) ?? [];
      const page = Number(url.searchParams.get("page") ?? "1");
      return json(all.slice((page - 1) * 100, page * 100));
    }
    if ((match = /^\/commits\/([0-9a-f]+)\/pulls$/.exec(rest)) && method === "GET") {
      const targetSha = match[1]!;
      const page = Number(url.searchParams.get("page") ?? "1");
      const matching = [...this.pulls.values()].filter((p) => p.head.sha === targetSha);
      return json(matching.slice((page - 1) * 100, page * 100));
    }
    if ((match = /^\/commits\/([0-9a-f]+)\/check-runs$/.exec(rest)) && method === "GET") {
      return json({ check_runs: this.checkRuns.filter((run) => run.head_sha === match![1] && run.name === url.searchParams.get("check_name")) });
    }
    if (rest === "/check-runs" && method === "POST") {
      const input = body as Omit<CheckRun, "id" | "app" | "patches">;
      const run: CheckRun = { ...input, id: this.nextId++, app: { id: Number(APP_ID) }, patches: 0 };
      this.checkRuns.push(run);
      return json(run, 201);
    }
    if ((match = /^\/check-runs\/(\d+)$/.exec(rest)) && method === "PATCH") {
      const run = this.checkRuns.find((entry) => entry.id === Number(match![1]));
      if (!run) return json({ message: "Not Found" }, 404);
      Object.assign(run, body);
      run.patches += 1;
      return json(run);
    }
    if ((match = /^\/issues\/(\d+)\/comments$/.exec(rest))) {
      const number = Number(match[1]);
      const list = this.comments.get(number) ?? [];
      if (method === "GET") return json(Number(url.searchParams.get("page") ?? "1") === 1 ? list : []);
      if (method === "POST") {
        const comment: Comment = {
          id: this.nextId++,
          body: (body as { body: string }).body,
          performed_via_github_app: { id: Number(APP_ID) },
          user: user(99, "velvet-cla[bot]", "Bot"),
        };
        this.comments.set(number, [...list, comment]);
        return json(comment, 201);
      }
    }
    if ((match = /^\/issues\/comments\/(\d+)$/.exec(rest)) && method === "PATCH") {
      for (const list of this.comments.values()) {
        const comment = list.find((entry) => entry.id === Number(match![1]));
        if (comment) {
          if (comment.performed_via_github_app?.id !== Number(APP_ID)) return json({ message: "Forbidden" }, 403);
          comment.body = (body as { body: string }).body;
          return json(comment);
        }
      }
      return json({ message: "Not Found" }, 404);
    }
    throw new Error(`unexpected GitHub request: ${method} ${input}`);
  };
}

export interface App {
  env: Env;
  db: TestDb;
  github: FakeGitHub;
  clock: { now: number };
  deps: Deps;
  request(path: string, init?: RequestInit & { ip?: string }): Promise<Response>;
}

export function createApp(overrides: Partial<Env> = {}): App {
  const db = createDb();
  const github = new FakeGitHub();
  const clock = { now: START };
  const env: Env = {
    DB: db,
    SITE_ORIGIN: ORIGIN,
    GITHUB_OWNER: "getvelvet",
    GITHUB_REPO: "velvet",
    MAINTAINER_LOGIN: "0xBreadguy",
    CLA_VERSION_SHA: "",
    GITHUB_APP_ID: APP_ID,
    GITHUB_OAUTH_CLIENT_ID: "Ov23li.oauthclient",
    TURNSTILE_SITE_KEY: "site-key",
    DOWNLOADER_CODE: "",
    GITHUB_APP_PRIVATE_KEY: PRIVATE_KEY_PKCS8,
    GITHUB_WEBHOOK_SECRET: WEBHOOK_SECRET,
    GITHUB_OAUTH_CLIENT_SECRET: "oauth-client-secret",
    TURNSTILE_SECRET_KEY: "turnstile-secret",
    SESSION_SECRET,
    IP_HASH_SALT: "test-ip-salt-0123456789abcdef",
    ...overrides,
  };
  const deps: Deps = { fetch: github.fetch, now: () => clock.now };
  return {
    env,
    db,
    github,
    clock,
    deps,
    request: (path, init = {}) => {
      const headers = new Headers(init.headers);
      if (!headers.has("CF-Connecting-IP")) headers.set("CF-Connecting-IP", init.ip ?? "203.0.113.7");
      return handleRequest(new Request(`${ORIGIN}${path}`, { ...init, headers, redirect: "manual" }), env, deps);
    },
  };
}

export function signature(body: string, secret = WEBHOOK_SECRET): string {
  return `sha256=${createHmac("sha256", secret).update(body).digest("hex")}`;
}

export function pullEvent(app: App, number: number, action = "opened", extra: Record<string, unknown> = {}): Record<string, unknown> {
  const pull = app.github.pulls.get(number);
  if (!pull) throw new Error(`no pull ${number} in the fake`);
  return {
    action,
    number,
    pull_request: { number, state: pull.state, head: { sha: pull.head.sha }, user: pull.user, commits: pull.commits },
    repository: { full_name: "getvelvet/velvet" },
    installation: { id: 77 },
    ...extra,
  };
}

export function deliver(app: App, payload: unknown, options: { event?: string; signature?: string | null } = {}): Promise<Response> {
  const body = JSON.stringify(payload);
  const headers: Record<string, string> = { "Content-Type": "application/json", "X-GitHub-Event": options.event ?? "pull_request" };
  const sig = options.signature === undefined ? signature(body) : options.signature;
  if (sig !== null) headers["X-Hub-Signature-256"] = sig;
  return app.request("/api/github/webhook", { method: "POST", headers, body });
}

/** Collects `name=value` pairs from Set-Cookie, dropping cookies the response cleared. */
export function cookiesFrom(response: Response): Map<string, { value: string; attributes: string }> {
  const jar = new Map<string, { value: string; attributes: string }>();
  for (const line of response.headers.getSetCookie()) {
    const [pair, ...attributes] = line.split("; ");
    const eq = pair!.indexOf("=");
    jar.set(pair!.slice(0, eq), { value: pair!.slice(eq + 1), attributes: attributes.join("; ") });
  }
  return jar;
}

export function cookieHeader(jar: Map<string, { value: string }>): string {
  return [...jar].filter(([, cookie]) => cookie.value !== "").map(([name, cookie]) => `${name}=${cookie.value}`).join("; ");
}

/** Walks the real OAuth round trip and returns the session cookie header for `account`. */
export async function signIn(app: App, account: GhUserJson, pr?: number): Promise<{ cookie: string; location: string }> {
  const start = await app.request(`/api/cla/oauth/start${pr ? `?pr=${pr}` : ""}`);
  const stateCookies = cookiesFrom(start);
  const state = new URL(start.headers.get("Location")!).searchParams.get("state")!;
  const code = `code-${account.id}`;
  app.github.oauthCodes.set(code, `user-token-${account.id}`);
  app.github.oauthUsers.set(`user-token-${account.id}`, account);
  const callback = await app.request(`/api/cla/oauth/callback?code=${code}&state=${state}`, { headers: { Cookie: cookieHeader(stateCookies) } });
  return { cookie: cookieHeader(cookiesFrom(callback)), location: callback.headers.get("Location") ?? "" };
}

export async function formFieldsFrom(app: App, cookie: string): Promise<{ csrf: string; version: string }> {
  const page = await (await app.request("/cla", { headers: { Cookie: cookie } })).text();
  return {
    csrf: /name="csrf" value="([0-9a-f]{64})"/.exec(page)?.[1] ?? "",
    version: /name="cla_version_sha" value="([^"]+)"/.exec(page)?.[1] ?? "",
  };
}

export async function csrfFrom(app: App, cookie: string): Promise<string> {
  return (await formFieldsFrom(app, cookie)).csrf;
}

export async function sign(
  app: App,
  cookie: string,
  fields: Record<string, string> = {},
  options: { origin?: string | null; ip?: string } = {},
): Promise<Response> {
  const form = await formFieldsFrom(app, cookie);
  const body = new URLSearchParams({
    csrf: form.csrf,
    cla_version_sha: form.version,
    agree: "yes",
    "cf-turnstile-response": TURNSTILE_OK,
    ...fields,
  });
  for (const [key, value] of Object.entries(fields)) if (value === "") body.delete(key);
  const headers: Record<string, string> = { "Content-Type": "application/x-www-form-urlencoded", Accept: "application/json", Cookie: cookie };
  if (options.origin !== null) headers.Origin = options.origin ?? ORIGIN;
  return app.request("/api/cla/sign", { method: "POST", headers, body: body.toString(), ip: options.ip });
}

/** Parsed JSON body. Typed loosely on purpose: tests assert on the shape they expect. */
export async function bodyOf(response: Response | Promise<Response>): Promise<any> {
  return (await response).json();
}
