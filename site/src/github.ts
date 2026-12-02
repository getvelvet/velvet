// The small slice of the GitHub REST API the CLA signer needs.

import { createAppJwt } from "./crypto.ts";
import type { Deps, Env, Repo } from "./env.ts";

const API = "https://api.github.com";
const USER_AGENT = "velvet-cla-signer";
const API_VERSION = "2022-11-28";

export class GitHubError extends Error {
  readonly status: number;
  constructor(status: number, message: string) {
    super(message);
    this.name = "GitHubError";
    this.status = status;
  }
}

export interface GhUser {
  id: number;
  login: string;
  type?: string;
}

export interface PullInfo {
  number: number;
  state: string;
  headSha: string;
  user: GhUser | null;
  /** Commit count GitHub reports for the pull request; used to detect a truncated commit list. */
  commitCount: number | null;
}

export interface PullCommit {
  sha: string;
  /** The GitHub account the author email maps to, or null when GitHub cannot map it. */
  author: GhUser | null;
  authorName: string;
  authorEmail: string;
  message: string;
}

export interface CheckRunInput {
  headSha: string;
  conclusion: "success" | "action_required";
  title: string;
  summary: string;
  detailsUrl: string;
}

export const CHECK_NAME = "Velvet CLA";

function asUser(value: unknown): GhUser | null {
  if (typeof value !== "object" || value === null) return null;
  const user = value as { id?: unknown; login?: unknown; type?: unknown };
  if (typeof user.id !== "number" || !Number.isSafeInteger(user.id) || user.id <= 0) return null;
  if (typeof user.login !== "string" || user.login === "") return null;
  return { id: user.id, login: user.login, type: typeof user.type === "string" ? user.type : undefined };
}

export function parsePull(value: unknown): PullInfo | null {
  if (typeof value !== "object" || value === null) return null;
  const pull = value as { number?: unknown; state?: unknown; head?: { sha?: unknown }; user?: unknown; commits?: unknown };
  if (typeof pull.number !== "number" || !Number.isSafeInteger(pull.number) || pull.number <= 0) return null;
  const sha = pull.head?.sha;
  if (typeof sha !== "string" || !/^[0-9a-f]{40,64}$/.test(sha)) return null;
  return {
    number: pull.number,
    state: typeof pull.state === "string" ? pull.state : "",
    headSha: sha,
    user: asUser(pull.user),
    commitCount: typeof pull.commits === "number" ? pull.commits : null,
  };
}

export class GitHubApi {
  private readonly deps: Deps;
  private readonly repo: Repo;
  private readonly token: string;

  constructor(deps: Deps, repo: Repo, token: string) {
    this.deps = deps;
    this.repo = repo;
    this.token = token;
  }

  private get base(): string {
    return `${API}/repos/${encodeURIComponent(this.repo.owner)}/${encodeURIComponent(this.repo.name)}`;
  }

  private async request(method: string, url: string, body?: unknown): Promise<unknown> {
    const response = await this.deps.fetch(url, {
      method,
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${this.token}`,
        "User-Agent": USER_AGENT,
        "X-GitHub-Api-Version": API_VERSION,
        ...(body === undefined ? {} : { "Content-Type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    if (!response.ok) {
      throw new GitHubError(response.status, `GitHub ${method} ${new URL(url).pathname} failed with ${response.status}`);
    }
    if (response.status === 204) return null;
    return response.json();
  }

  private async paginate(url: string, maxPages: number): Promise<unknown[]> {
    const items: unknown[] = [];
    for (let page = 1; page <= maxPages; page++) {
      const separator = url.includes("?") ? "&" : "?";
      const batch = await this.request("GET", `${url}${separator}per_page=100&page=${page}`);
      if (!Array.isArray(batch)) throw new GitHubError(502, "GitHub returned an unexpected list shape");
      items.push(...batch);
      if (batch.length < 100) break;
    }
    return items;
  }

  async getPull(number: number): Promise<PullInfo> {
    const pull = parsePull(await this.request("GET", `${this.base}/pulls/${number}`));
    if (!pull) throw new GitHubError(502, "GitHub returned an unexpected pull request shape");
    return pull;
  }

  /** Every open pull request whose current head commit is `headSha` (including commits already on the default branch). */
  async listOpenPullsAtHead(headSha: string): Promise<{ pulls: PullInfo[]; truncated: boolean }> {
    const maxPages = 5;
    const raw = await this.paginate(`${this.base}/pulls?state=open`, maxPages);
    const open: PullInfo[] = [];
    for (const entry of raw) {
      const pull = parsePull(entry);
      if (pull && pull.state === "open" && pull.headSha === headSha) open.push(pull);
    }
    return { pulls: open, truncated: raw.length >= maxPages * 100 };
  }

  /** GitHub lists at most 250 commits for a pull request; callers compare against PullInfo.commitCount. */
  async listPullCommits(number: number): Promise<PullCommit[]> {
    const raw = await this.paginate(`${this.base}/pulls/${number}/commits`, 3);
    return raw.map((entry) => {
      const item = entry as {
        sha?: unknown;
        author?: unknown;
        commit?: { author?: { name?: unknown; email?: unknown } | null; message?: unknown };
      };
      return {
        sha: typeof item.sha === "string" ? item.sha : "",
        author: asUser(item.author),
        authorName: typeof item.commit?.author?.name === "string" ? item.commit.author.name : "",
        authorEmail: typeof item.commit?.author?.email === "string" ? item.commit.author.email : "",
        message: typeof item.commit?.message === "string" ? item.commit.message : "",
      };
    });
  }

  async getUserByLogin(login: string): Promise<GhUser | null> {
    try {
      return asUser(await this.request("GET", `${API}/users/${encodeURIComponent(login)}`));
    } catch (error) {
      if (error instanceof GitHubError && error.status === 404) return null;
      throw error;
    }
  }

  /** Our own check run on this commit, if one exists. Check runs can only be edited by the App that made them. */
  async findCheckRun(headSha: string, appId: string): Promise<number | null> {
    const result = (await this.request(
      "GET",
      `${this.base}/commits/${headSha}/check-runs?check_name=${encodeURIComponent(CHECK_NAME)}&per_page=100`,
    )) as { check_runs?: unknown };
    if (!Array.isArray(result?.check_runs)) return null;
    for (const entry of result.check_runs) {
      const run = entry as { id?: unknown; name?: unknown; app?: { id?: unknown } };
      if (run.name === CHECK_NAME && typeof run.id === "number" && String(run.app?.id) === appId) return run.id;
    }
    return null;
  }

  async publishCheckRun(input: CheckRunInput, appId: string): Promise<void> {
    const fields = {
      name: CHECK_NAME,
      status: "completed",
      conclusion: input.conclusion,
      details_url: input.detailsUrl,
      output: { title: input.title, summary: input.summary },
    };
    const existing = await this.findCheckRun(input.headSha, appId);
    if (existing !== null) {
      await this.request("PATCH", `${this.base}/check-runs/${existing}`, fields);
    } else {
      await this.request("POST", `${this.base}/check-runs`, { ...fields, head_sha: input.headSha });
    }
  }

  /** The one comment we own on this pull request: carries the sentinel and was posted through our App. */
  async findOwnComment(number: number, sentinel: string, appId: string): Promise<{ id: number; body: string } | null> {
    const comments = await this.paginate(`${this.base}/issues/${number}/comments`, 5);
    for (const entry of comments) {
      const comment = entry as { id?: unknown; body?: unknown; performed_via_github_app?: { id?: unknown } | null };
      if (typeof comment.id !== "number" || typeof comment.body !== "string") continue;
      if (!comment.body.includes(sentinel)) continue;
      // Anyone can paste the sentinel; only a comment made through our App is ours to edit.
      if (String(comment.performed_via_github_app?.id) !== appId) continue;
      return { id: comment.id, body: comment.body };
    }
    return null;
  }

  async createComment(number: number, body: string): Promise<number | null> {
    const created = (await this.request("POST", `${this.base}/issues/${number}/comments`, { body })) as { id?: unknown };
    return typeof created?.id === "number" ? created.id : null;
  }

  async patchComment(commentId: number, body: string): Promise<void> {
    await this.request("PATCH", `${this.base}/issues/comments/${commentId}`, { body });
  }

  async upsertComment(number: number, sentinel: string, appId: string, body: string, createIfMissing: boolean): Promise<number | null> {
    const existing = await this.findOwnComment(number, sentinel, appId);
    if (existing) {
      if (existing.body !== body) await this.patchComment(existing.id, body);
      return existing.id;
    }
    if (createIfMissing) return this.createComment(number, body);
    return null;
  }
}

/** Mints an installation token scoped to the one repository and the three permissions the signer uses. */
export async function createInstallationToken(deps: Deps, env: Env, repo: Repo, installationId: number): Promise<string> {
  if (!env.GITHUB_APP_ID || !env.GITHUB_APP_PRIVATE_KEY) throw new GitHubError(503, "GitHub App credentials are not configured");
  const jwt = await createAppJwt(env.GITHUB_APP_ID, env.GITHUB_APP_PRIVATE_KEY, deps.now());
  const response = await deps.fetch(`${API}/app/installations/${installationId}/access_tokens`, {
    method: "POST",
    headers: {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${jwt}`,
      "Content-Type": "application/json",
      "User-Agent": USER_AGENT,
      "X-GitHub-Api-Version": API_VERSION,
    },
    body: JSON.stringify({
      repositories: [repo.name],
      permissions: { checks: "write", pull_requests: "write", contents: "read" },
    }),
  });
  if (!response.ok) throw new GitHubError(response.status, `GitHub installation token request failed with ${response.status}`);
  const result = (await response.json()) as { token?: unknown };
  if (typeof result.token !== "string" || result.token === "") throw new GitHubError(502, "GitHub returned no installation token");
  return result.token;
}

/** OAuth web flow, step 2: trade the one-time code for a read:user token from the dedicated OAuth App, read the profile, discard the token. */
export async function fetchOAuthUser(deps: Deps, env: Env, code: string, redirectUri: string): Promise<GhUser | null> {
  if (!env.GITHUB_OAUTH_CLIENT_ID || !env.GITHUB_OAUTH_CLIENT_SECRET) return null;
  try {
    const tokenResponse = await deps.fetch("https://github.com/login/oauth/access_token", {
      method: "POST",
      headers: { Accept: "application/json", "Content-Type": "application/json", "User-Agent": USER_AGENT },
      body: JSON.stringify({
        client_id: env.GITHUB_OAUTH_CLIENT_ID,
        client_secret: env.GITHUB_OAUTH_CLIENT_SECRET,
        code,
        redirect_uri: redirectUri,
      }),
    });
    if (!tokenResponse.ok) return null;
    const token = ((await tokenResponse.json()) as { access_token?: unknown }).access_token;
    if (typeof token !== "string" || token === "") return null;
    const userResponse = await deps.fetch(`${API}/user`, {
      headers: {
        Accept: "application/vnd.github+json",
        Authorization: `Bearer ${token}`,
        "User-Agent": USER_AGENT,
        "X-GitHub-Api-Version": API_VERSION,
      },
    });
    if (!userResponse.ok) return null;
    const user = asUser(await userResponse.json());
    // Only people sign. An App or bot account that somehow completes OAuth is turned away.
    if (!user || user.type === "Bot" || user.login.endsWith("[bot]")) return null;
    return user;
  } catch {
    return null;
  }
}
