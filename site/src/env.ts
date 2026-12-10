// Runtime bindings. The D1 and Assets shapes are declared structurally so the Worker,
// its tests, and the type checker need no Cloudflare type packages.

export interface D1RunResult {
  meta?: { changes?: number };
  changes?: number;
}

export interface D1Statement {
  bind(...values: unknown[]): D1Statement;
  first<T = Record<string, unknown>>(): Promise<T | null>;
  all<T = Record<string, unknown>>(): Promise<{ results: T[] }>;
  run(): Promise<D1RunResult>;
}

export interface D1Like {
  prepare(sql: string): D1Statement;
  batch(statements: D1Statement[]): Promise<unknown[]>;
}

export interface Env {
  DB: D1Like;
  ASSETS?: { fetch(request: Request): Promise<Response> };

  // Plain vars (wrangler.toml)
  SITE_ORIGIN?: string;
  GITHUB_OWNER?: string;
  GITHUB_REPO?: string;
  MAINTAINER_LOGIN?: string;
  CLA_VERSION_SHA?: string;
  /** GitHub App ("Velvet CLA") for webhooks, Check Runs, and PR comments only. */
  GITHUB_APP_ID?: string;
  /** Dedicated GitHub OAuth App ("Velvet CLA Sign-In") with read:user scope only. */
  GITHUB_OAUTH_CLIENT_ID?: string;
  TURNSTILE_SITE_KEY?: string;
  DOWNLOADER_CODE?: string;

  // Secrets (wrangler secret put)
  GITHUB_APP_PRIVATE_KEY?: string;
  GITHUB_WEBHOOK_SECRET?: string;
  GITHUB_OAUTH_CLIENT_SECRET?: string;
  TURNSTILE_SECRET_KEY?: string;
  SESSION_SECRET?: string;
  IP_HASH_SALT?: string;
}

/** Outbound fetch and the clock are injected so every route can be tested offline. */
export interface Deps {
  fetch: (input: string, init?: RequestInit) => Promise<Response>;
  now: () => number;
}

export interface Repo {
  owner: string;
  name: string;
}

/** The optional companion pack of stream and debrid plugins, published from its own repository. */
export const PROVIDER_PACK_URL = "https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz";

export function repoOf(env: Env): Repo {
  return { owner: env.GITHUB_OWNER?.trim() || "getvelvet", name: env.GITHUB_REPO?.trim() || "velvet" };
}

export function maintainerLogin(env: Env): string {
  return env.MAINTAINER_LOGIN?.trim() || "0xBreadguy";
}

export function siteOrigin(env: Env, request: Request): string {
  const configured = env.SITE_ORIGIN?.trim().replace(/\/+$/, "");
  return configured || new URL(request.url).origin;
}

export function repoUrl(env: Env): string {
  const repo = repoOf(env);
  return `https://github.com/${repo.owner}/${repo.name}`;
}
