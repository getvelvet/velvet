// Decides whether a pull request's contributors are covered by the CLA.
//
// The rule, in order:
//   1. Every person attached to the pull request must have signed: the authenticated account
//      that opened it, every commit author, and every Co-authored-by trailer. People are
//      identified by GitHub's immutable numeric user ID.
//   2. An identity that cannot be tied to a GitHub account is treated as unsigned. When GitHub
//      does not link a commit's author email to a GitHub account (`commit.author === null`),
//      only known AI/bot tool addresses are classified as agents/infra; any other address is
//      unmapped and blocks the check. Nothing fails open.
//   3. Bots and AI tools cannot sign. A pull request opened by a non-infrastructure bot stays
//      blocked even if commits or trailers name a signed person: only the authenticated PR
//      opener can take human responsibility for AI/bot co-authors.
//   4. The project owner and a short list of infrastructure bots pass on their own when they
//      open the pull request.

import type { GhUser, PullCommit } from "../github.ts";

/** Dependency and CI bots whose pull requests need no human signature. Lowercase. */
export const INFRA_BOTS: ReadonlySet<string> = new Set(["dependabot[bot]", "github-actions[bot]", "renovate[bot]"]);

/** Commit emails used by AI coding tools. They identify a tool, never a person. Lowercase. */
export const AI_EMAILS: ReadonlySet<string> = new Set([
  "noreply@anthropic.com",
  "claude@anthropic.com",
  "noreply@openai.com",
  "codex@openai.com",
  "copilot@github.com",
  "cursoragent@cursor.com",
  "aider@aider.chat",
  "amp@ampcode.com",
]);

/** GitHub accounts that are AI agents but do not carry a `[bot]` suffix. Lowercase. */
export const AI_LOGINS: ReadonlySet<string> = new Set(["copilot"]);

export interface Person {
  id: number;
  login: string;
}

export type Classified =
  | { kind: "owner"; login: string }
  | { kind: "infra"; label: string }
  | { kind: "agent"; label: string }
  | { kind: "person"; id: number; login: string }
  | { kind: "legacy"; login: string }
  | { kind: "unmapped"; label: string };

export interface EvaluateInput {
  ownerLogin: string;
  opener: GhUser | null;
  commits: PullCommit[];
  /** Commit count the pull request reports, to detect a truncated commit list. */
  expectedCommitCount: number | null;
  /** Which of these user IDs have signed the current agreement version. */
  signedIds: (ids: number[]) => Promise<Set<number>>;
  /** Resolves a login to its account, for legacy `login@users.noreply.github.com` trailers. */
  resolveLogin: (login: string) => Promise<GhUser | null>;
}

export interface Evaluation {
  conclusion: "success" | "action_required";
  /** People who still need to sign. */
  unsigned: Person[];
  /** Identities that could not be tied to a GitHub account (display labels, emails masked). */
  unmapped: string[];
  /** True when bots or AI tools are the only authors and no signed person is attached. */
  agentOnly: boolean;
  /** True when GitHub returned fewer commits than the pull request has. */
  truncated: boolean;
  signed: Person[];
  agents: string[];
  /** Owner and infrastructure bots, by display label. */
  exempt: string[];
}

const NOREPLY = /^(?:(\d{1,12})\+)?([a-z0-9](?:[a-z0-9_-]{0,38})(?:\[bot\])?)@users\.noreply\.github\.com$/;

/** Strips control/bidi chars and Markdown/HTML/mention syntax from untrusted git author labels. */
export function sanitizeLabel(raw: string, maxLen = 64): string {
  const cleaned = raw
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/g, " ")
    .replace(/[`\\<>[\]()!*_~|#@]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  if (cleaned.length <= maxLen) return cleaned;
  return `${cleaned.slice(0, maxLen - 1).trimEnd()}…`;
}

/** `jane.doe@example.com` -> `j***@example.com`. Check output is public; the full address stays in git. */
export function maskEmail(email: string): string {
  const trimmed = email.trim();
  const at = trimmed.lastIndexOf("@");
  if (at <= 0) return "an unrecognised address";
  const domain = trimmed.slice(at + 1);
  if (!/^[a-z0-9.-]+$/i.test(domain) || !domain.includes(".")) return "an unrecognised address";
  const first = /[a-z0-9]/i.test(trimmed[0]!) ? trimmed[0]! : "*";
  return `${first}***@${domain}`;
}

function isBotAccount(user: GhUser): boolean {
  return user.type === "Bot" || user.login.toLowerCase().endsWith("[bot]") || AI_LOGINS.has(user.login.toLowerCase());
}

export function classifyUser(user: GhUser, ownerLogin: string): Classified {
  const login = user.login.toLowerCase();
  if (INFRA_BOTS.has(login)) return { kind: "infra", label: user.login };
  if (isBotAccount(user)) return { kind: "agent", label: user.login };
  if (login === ownerLogin.toLowerCase()) return { kind: "owner", login: user.login };
  return { kind: "person", id: user.id, login: user.login };
}

export function classifyEmail(rawEmail: string, name: string, allowHumanNoreply = true, ownerLogin = ""): Classified {
  const email = rawEmail.trim().toLowerCase();
  const safeName = sanitizeLabel(name);
  if (email === "") return { kind: "unmapped", label: safeName ? `${safeName} (no email)` : "an author with no email" };
  if (AI_EMAILS.has(email)) return { kind: "agent", label: safeName || email };
  const match = NOREPLY.exec(email);
  if (match) {
    const login = match[2]!;
    if (INFRA_BOTS.has(login)) return { kind: "infra", label: login };
    if (login.endsWith("[bot]") || AI_LOGINS.has(login)) return { kind: "agent", label: login };
    if (allowHumanNoreply) {
      if (match[1]) {
        const id = Number(match[1]);
        if (Number.isSafeInteger(id) && id > 0) {
          if (ownerLogin && login === ownerLogin.toLowerCase()) return { kind: "owner", login: ownerLogin };
          return { kind: "person", id, login };
        }
      }
      return { kind: "legacy", login };
    }
  }
  return { kind: "unmapped", label: maskEmail(email) };
}

/** `Co-authored-by: Name <email>` trailers, as git and GitHub read them. */
export function coAuthors(message: string): { name: string; email: string }[] {
  const found: { name: string; email: string }[] = [];
  for (const line of message.split(/\r?\n/)) {
    const match = /^\s*co-authored-by:\s*(.*?)\s*<([^<>\s]*)>\s*$/i.exec(line);
    if (match) {
      found.push({ name: match[1]!, email: match[2]! });
    } else if (/^\s*co-authored-by:/i.test(line)) {
      // A trailer we cannot parse still names someone. Count it rather than skip it.
      found.push({ name: line.replace(/^\s*co-authored-by:\s*/i, "").slice(0, 60), email: "" });
    }
  }
  return found;
}

export async function evaluate(input: EvaluateInput): Promise<Evaluation> {
  const openerClass = input.opener ? classifyUser(input.opener, input.ownerLogin) : null;
  const classified: Classified[] = [];
  if (openerClass) classified.push(openerClass);
  for (const commit of input.commits) {
    // When GitHub did not map a commit's author to an account, never accept a raw noreply
    // email as a verified human; only known AI/bot tool addresses are classified as such.
    classified.push(
      commit.author ? classifyUser(commit.author, input.ownerLogin) : classifyEmail(commit.authorEmail, commit.authorName, false),
    );
    for (const trailer of coAuthors(commit.message)) {
      classified.push(classifyEmail(trailer.email, trailer.name, true, input.ownerLogin));
    }
  }

  const people = new Map<number, string>();
  const unmapped = new Set<string>();
  const agents = new Set<string>();
  const exempt = new Set<string>();

  const legacyLogins = new Set<string>();
  for (const identity of classified) {
    switch (identity.kind) {
      case "owner":
        exempt.add(identity.login);
        break;
      case "infra":
        exempt.add(identity.label);
        break;
      case "agent":
        agents.add(identity.label);
        break;
      case "person":
        if (!people.has(identity.id)) people.set(identity.id, identity.login);
        break;
      case "legacy":
        legacyLogins.add(identity.login);
        break;
      case "unmapped":
        unmapped.add(identity.label);
        break;
    }
  }

  for (const login of legacyLogins) {
    const user = await input.resolveLogin(login);
    if (!user) {
      unmapped.add(`${login}@users.noreply.github.com`);
      continue;
    }
    const resolved = classifyUser(user, input.ownerLogin);
    if (resolved.kind === "owner") {
      exempt.add(resolved.login);
    } else if (resolved.kind === "infra") {
      exempt.add(resolved.label);
    } else if (resolved.kind === "agent") {
      agents.add(resolved.label);
    } else if (resolved.kind === "person" && !people.has(resolved.id)) {
      people.set(resolved.id, resolved.login);
    }
  }

  const signedSet = people.size > 0 ? await input.signedIds([...people.keys()]) : new Set<number>();
  const signed: Person[] = [];
  const unsigned: Person[] = [];
  for (const [id, login] of people) (signedSet.has(id) ? signed : unsigned).push({ id, login });

  const truncated =
    input.commits.length === 0 || (input.expectedCommitCount !== null && input.expectedCommitCount !== input.commits.length);
  // Only the authenticated PR opener can take human responsibility for bot/AI commits,
  // or qualify for the infrastructure-bot exemption. Self-declared commit authors and
  // Co-authored-by trailers can never release a bot-opened PR hold, and an infrastructure
  // bot never vouches for an AI author.
  const openerResponsible =
    openerClass?.kind === "owner" || (openerClass?.kind === "person" && signedSet.has(openerClass.id));
  const openerIsInfra = openerClass?.kind === "infra";
  const agentOnly =
    openerClass?.kind === "agent" || (agents.size > 0 && !openerResponsible && unsigned.length === 0);
  const nobodyAtAll = !openerResponsible && !openerIsInfra && unsigned.length === 0 && agents.size === 0;

  const blocked = unsigned.length > 0 || unmapped.size > 0 || agentOnly || truncated || nobodyAtAll;
  return {
    conclusion: blocked ? "action_required" : "success",
    unsigned,
    unmapped: [...unmapped],
    agentOnly,
    truncated,
    signed,
    agents: [...agents],
    exempt: [...exempt],
  };
}
