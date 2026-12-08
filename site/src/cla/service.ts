// Evaluates one pull request and publishes the result: the "Velvet CLA" check run, the hold
// rows in D1, and a single pull request comment that is edited in place, never repeated.

import {
  claimPrComment,
  clearPendingIfLeaseHeld,
  deletePrComment,
  getPrComment,
  getShaLeaseState,
  pendingForUser,
  recordPrComment,
  refreshShaLease,
  releasePrCommentClaim,
  releaseShaLease,
  releaseShaLeaseIfUnchanged,
  replacePendingIfLeaseHeld,
  signedIds,
  tryAcquireOrBumpShaLease,
} from "../db.ts";
import { randomToken, sha256Hex } from "../crypto.ts";
import type { Deps, Env } from "../env.ts";
import { maintainerLogin, repoOf } from "../env.ts";
import { createInstallationToken, GitHubApi, GitHubError, type PullCommit, type PullInfo } from "../github.ts";
import { CLA_TEXT_SHA256 } from "./text.ts";
import { evaluate, type Evaluation } from "./evaluate.ts";

export const COMMENT_SENTINEL = "<!-- velvet-cla-check -->";

/** Page size for draining held pull requests after a signature lands. */
const RECHECK_PAGE_SIZE = 50;
/** Stale comment-creation claim expiry (30s) in case a worker died mid-POST. */
const COMMENT_CLAIM_STALE_MS = 30_000;
/** Per-SHA mutual-exclusion lease TTL (30s) serializing check-run publication. */
const SHA_LEASE_MS = 30_000;
/** Maximum evaluation passes under a held SHA lease before failing closed with 503. */
const MAX_EVAL_PASSES = 3;

export function claVersion(env: Env): string {
  return env.CLA_VERSION_SHA?.trim() || CLA_TEXT_SHA256;
}

export class ScanIncompleteError extends GitHubError {
  constructor(message = "open pull request scan incomplete") {
    super(503, message);
    this.name = "ScanIncompleteError";
  }
}

const GITHUB_LOGIN = /^[a-z0-9](?:[a-z0-9-]{0,38})$/i;

function inlineCode(raw: string): string {
  const clean = raw
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069`]/g, " ")
    .replace(/\s+/g, " ")
    .trim();
  const bounded = clean.length > 80 ? `${clean.slice(0, 79).trimEnd()}…` : clean;
  return `\`${bounded || "unrecognised"}\``;
}

function mention(login: string): string {
  return GITHUB_LOGIN.test(login) ? `@${login}` : inlineCode(login);
}

function list(items: string[]): string {
  return items.join(", ");
}

export function describe(evaluation: Evaluation, signUrl: string): { title: string; summary: string; comment: string } {
  if (evaluation.conclusion === "success") {
    const lines: string[] = [];
    if (evaluation.signed.length > 0) lines.push(`Signed: ${list(evaluation.signed.map((person) => mention(person.login)))}.`);
    if (evaluation.exempt.length > 0) lines.push(`No signature needed: ${list(evaluation.exempt.map(inlineCode))}.`);
    if (evaluation.agents.length > 0) lines.push(`AI and bot co-authors, covered by a signed person: ${list(evaluation.agents.map(inlineCode))}.`);
    const summary = lines.join("\n") || "Every contributor is covered.";
    return {
      title: "Every contributor is covered",
      summary,
      comment: `${COMMENT_SENTINEL}\n**Velvet CLA** · Every contributor on this pull request is covered. Thank you.`,
    };
  }

  const steps: string[] = [];
  if (evaluation.unsigned.length > 0) {
    steps.push(
      `${list(evaluation.unsigned.map((person) => mention(person.login)))}: please sign the [Velvet Contributor License Agreement](${signUrl}). It takes about a minute and covers every future pull request.`,
    );
  }
  if (evaluation.unmapped.length > 0) {
    steps.push(
      `These commit authors or co-authors are not linked to a GitHub account: ${list(evaluation.unmapped.map(inlineCode))}. Add the address to the right GitHub account, or rewrite the commit with a GitHub-linked address, then push again.`,
    );
  }
  if (evaluation.agentOnly) {
    steps.push(
      `This pull request was opened by a bot or AI account (${list(evaluation.agents.map(inlineCode))}). Bots cannot sign the CLA, and self-declared \`Co-authored-by\` trailers do not satisfy human ownership. A human contributor who has signed the [Velvet CLA](${signUrl}) must open the pull request themselves.`,
    );
  }
  if (evaluation.truncated) {
    steps.push("The commit list could not be read in full (GitHub lists at most 250 commits per pull request). Split the pull request, or squash it, so every author can be checked.");
  }
  if (steps.length === 0) steps.push("No contributor could be identified on this pull request.");
  const body = steps.map((step) => `- ${step}`).join("\n");
  const covered = evaluation.signed.length > 0 ? `\n\nAlready signed: ${list(evaluation.signed.map((person) => mention(person.login)))}.` : "";
  return {
    title: evaluation.unsigned.length > 0 ? "Signature needed" : "Contributor check needs attention",
    summary: `${body}${covered}\n\nThis check updates by itself once the agreement is signed.`,
    comment: `${COMMENT_SENTINEL}\n**Velvet CLA** · This pull request is waiting on the contributor agreement.\n\n${body}${covered}\n\nThis comment and the check update by themselves once that is done.`,
  };
}

export interface PublishResult {
  pr: number;
  conclusion: "success" | "action_required" | "closed";
  headSha?: string;
}

/**
 * Fetches the authoritative live pull request and its commit list, verifying that the commit
 * list actually ends at the pull request's current head SHA (unless truncated past GitHub's
 * 250-commit API cap, which fails closed during evaluation). Retries once if a push landed
 * between the two reads; throws 503 if still moving so we never certify the wrong revision.
 */
async function fetchConsistentPull(api: GitHubApi, prNumber: number): Promise<{ pull: PullInfo; commits: PullCommit[] } | null> {
  for (let attempt = 0; attempt < 2; attempt++) {
    const pull = await api.getPull(prNumber);
    if (pull.state !== "open") return null;
    const commits = await api.listPullCommits(pull.number);
    const overApiCap = pull.commitCount !== null && pull.commitCount > commits.length && commits.length >= 250;
    const headPresent = commits.some((commit) => commit.sha === pull.headSha);
    if (headPresent || overApiCap) return { pull, commits };
  }
  throw new GitHubError(503, "pull request head moved while reading commits");
}

/**
 * Coordinates PR comment updates through D1 so concurrent webhook/sign deliveries never post
 * duplicate CLA comments on the same pull request.
 */
async function syncPrComment(
  env: Env,
  deps: Deps,
  api: GitHubApi,
  prNumber: number,
  appId: string,
  body: string,
  createIfMissing: boolean,
): Promise<void> {
  const nowIso = new Date(deps.now()).toISOString();
  const bodyHash = await sha256Hex(body);
  const stored = await getPrComment(env.DB, prNumber);
  if (stored?.comment_id) {
    if (stored.body_hash === bodyHash) return;
    try {
      await api.patchComment(stored.comment_id, body);
      await recordPrComment(env.DB, prNumber, stored.comment_id, bodyHash, nowIso);
      return;
    } catch (error) {
      if (!(error instanceof GitHubError && error.status === 404)) throw error;
      // The stored comment was deleted on GitHub; clear it so we can find or recreate cleanly.
      await deletePrComment(env.DB, prNumber);
    }
  }

  const existing = await api.findOwnComment(prNumber, COMMENT_SENTINEL, appId);
  if (existing) {
    if (existing.body !== body) await api.patchComment(existing.id, body);
    await recordPrComment(env.DB, prNumber, existing.id, bodyHash, nowIso);
    return;
  }

  if (!createIfMissing) return;

  const staleBefore = new Date(deps.now() - COMMENT_CLAIM_STALE_MS).toISOString();
  const claimed = await claimPrComment(env.DB, prNumber, nowIso, staleBefore);
  if (!claimed) {
    // Another worker is creating or just created the comment; patch it if its ID is now recorded.
    const after = await getPrComment(env.DB, prNumber);
    if (after?.comment_id && after.body_hash !== bodyHash) {
      await api.patchComment(after.comment_id, body);
      await recordPrComment(env.DB, prNumber, after.comment_id, bodyHash, nowIso);
    }
    return;
  }

  try {
    const createdId = await api.createComment(prNumber, body);
    if (createdId !== null) {
      await recordPrComment(env.DB, prNumber, createdId, bodyHash, nowIso);
    } else {
      await releasePrCommentClaim(env.DB, prNumber);
    }
  } catch (error) {
    await releasePrCommentClaim(env.DB, prNumber);
    throw error;
  }
}

interface ShaEvalOutcome {
  evaluatedFocus: boolean;
  focusConclusion: "success" | "action_required" | null;
  conclusion: "success" | "action_required" | null;
}

/**
 * Evaluates and publishes the authoritative "Velvet CLA" check run for a single commit `targetSha`
 * under an exclusive per-SHA D1 lease. At most one Worker holds the lease for `targetSha` at a
 * time, eliminating concurrent check-run overwrites across sibling PRs, signers, and close events:
 * - Any concurrent event that arrives while the lease is held bumps `rev` in D1, causing the active
 *   lease holder to re-evaluate `targetSha` before atomically releasing the lease.
 * - Because only the active lease holder may publish on `targetSha`, fail-closed resets on error or
 *   retry exhaustion can never overwrite a valid sibling's `success` check.
 */
async function evaluateSha(
  env: Env,
  deps: Deps,
  api: GitHubApi,
  targetSha: string,
  focusPr: number | null,
  installationId: number,
  origin: string,
  pruneIfAbsentPr: number | null = null,
  allowCatchHeal = true,
): Promise<ShaEvalOutcome> {
  const repo = repoOf(env);
  const appId = env.GITHUB_APP_ID ?? "";
  const version = claVersion(env);
  const defaultSignUrl = focusPr ? `${origin}/cla?pr=${focusPr}` : `${origin}/cla`;

  let leaseOwner = randomToken(16);
  const initialLease = await tryAcquireOrBumpShaLease(env.DB, targetSha, leaseOwner, deps.now() + SHA_LEASE_MS, deps.now());
  if (!initialLease.acquired) {
    // Another Worker holds an active lease for `targetSha`, and our single-statement update
    // atomically bumped `rev` so the active holder is guaranteed to re-evaluate before releasing.
    throw new GitHubError(503, "commit check evaluation already in progress");
  }

  const evalOne = async (target: PullInfo, targetCommits: PullCommit[]): Promise<Evaluation> =>
    evaluate({
      ownerLogin: maintainerLogin(env),
      opener: target.user,
      commits: targetCommits,
      expectedCommitCount: target.commitCount,
      signedIds: (ids) => signedIds(env.DB, ids, version),
      resolveLogin: (login) => api.getUserByLogin(login),
    });

  let rev = initialLease.rev;
  let publishedSuccess = false;
  let racedAfterWrite = false;
  let released = false;
  let recoveredLostLease = false;
  let justReacquired = false;

  const ensureStillOwnsLease = async (): Promise<{ rev: number }> => {
    const state = await getShaLeaseState(env.DB, targetSha);
    if (!state || state.leaseOwner !== leaseOwner || state.leaseUntil <= deps.now()) {
      throw new GitHubError(503, "commit check lease expired before publication");
    }
    return { rev: state.rev };
  };

  /**
   * Handles a write whose lease expired while `publishCheckRun` was in flight (meaning our stale
   * write may have overwritten a successor's check run). Atomically either re-acquires a fresh
   * lease for one bounded healing pass (if the successor already released) OR bumps the active
   * successor's `rev` so the successor immediately overwrites our stale write.
   */
  const handleLostLeaseAfterWrite = async (): Promise<boolean> => {
    const nextOwner = randomToken(16);
    const recovery = await tryAcquireOrBumpShaLease(env.DB, targetSha, nextOwner, deps.now() + SHA_LEASE_MS, deps.now());
    if (recovery.acquired) {
      leaseOwner = nextOwner;
      rev = recovery.rev;
      if (!recoveredLostLease) {
        recoveredLostLease = true;
        justReacquired = true;
        return true;
      }
      throw new GitHubError(503, "commit check lease lost repeatedly during publication");
    }
    // An active successor holds the lease and just received our atomic `rev` bump; do not write again.
    publishedSuccess = false;
    racedAfterWrite = false;
    throw new GitHubError(503, "commit check lease lost during check publication");
  };

  try {
    for (let pass = 0; pass < MAX_EVAL_PASSES || justReacquired; pass++) {
      if (justReacquired) {
        justReacquired = false;
      } else if (pass > 0) {
        const refreshed = await refreshShaLease(env.DB, targetSha, leaseOwner, deps.now() + SHA_LEASE_MS);
        if (refreshed === null) {
          throw new GitHubError(503, "commit check lease lost before retry");
        }
        rev = refreshed;
      }

      const openScan = await api.listOpenPullsAtHead(targetSha);
      const scannedPrNumbers = new Set(openScan.pulls.map((candidate) => candidate.number));
      let scanIncomplete = openScan.truncated;
      // `listOpenPullsAtHead` is page-capped; directly verify `focusPr` and `pruneIfAbsentPr` if
      // omitted from the scan so a live open PR outside the scan window is never treated as absent.
      const candidateNumbers = [...openScan.pulls.map((candidate) => candidate.number)];
      const directCheckedNumbers = new Set<number>();
      for (const directPr of [focusPr, pruneIfAbsentPr]) {
        if (directPr !== null && !scannedPrNumbers.has(directPr)) {
          scannedPrNumbers.add(directPr);
          directCheckedNumbers.add(directPr);
          candidateNumbers.push(directPr);
        }
      }

      interface EvaluatedPr {
        pull: PullInfo;
        evaluation: Evaluation;
        text: ReturnType<typeof describe>;
      }
      const evaluated: EvaluatedPr[] = [];
      for (const candidateNumber of candidateNumbers) {
        const consistent = await fetchConsistentPull(api, candidateNumber);
        if (!consistent) {
          await clearPendingIfLeaseHeld(env.DB, candidateNumber, targetSha, leaseOwner, deps.now(), rev);
          continue;
        }
        if (consistent.pull.headSha !== targetSha) {
          continue;
        }
        // If a PR omitted by the open-PR list scan is genuinely open at `targetSha`, the scan was
        // incomplete (e.g. capped or lagging), so we must not certify `success` without seeing all siblings.
        if (directCheckedNumbers.has(candidateNumber)) {
          scanIncomplete = true;
        }
        const evaluation = await evalOne(consistent.pull, consistent.commits);
        if (evaluation.conclusion === "action_required") {
          const rows = evaluation.unsigned.map((person) => ({ userId: person.id, login: person.login, reason: "unsigned" }));
          if (rows.length === 0) {
            const reason = evaluation.unmapped.length > 0 ? "unmapped" : evaluation.agentOnly ? "agent_only" : "unverified";
            rows.push({ userId: 0, login: "", reason });
          }
          await replacePendingIfLeaseHeld(
            env.DB,
            consistent.pull.number,
            rows,
            targetSha,
            installationId,
            new Date(deps.now()).toISOString(),
            leaseOwner,
            deps.now(),
            rev,
          );
        }
        evaluated.push({
          pull: consistent.pull,
          evaluation,
          text: describe(evaluation, `${origin}/cla?pr=${consistent.pull.number}`),
        });
      }

      // If no open PR points at `targetSha` anymore, reset if we published `success` OR if the
      // open-PR scan was truncated (so an unseen unsigned sibling cannot inherit a passing check).
      if (evaluated.length === 0) {
        if (publishedSuccess || scanIncomplete) {
          const pre = await ensureStillOwnsLease();
          if (pre.rev !== rev) {
            if (pass + 1 < MAX_EVAL_PASSES) continue;
            throw new GitHubError(503, "commit state changed concurrently before reset");
          }
          await api.publishCheckRun(
            {
              headSha: targetSha,
              conclusion: "action_required",
              title: scanIncomplete
                ? "Open pull request scan incomplete — verification required"
                : "Concurrent pull request update — recheck required",
              summary: scanIncomplete
                ? "The open pull request scan for this commit was incomplete. Please re-run the check once open pull requests settle."
                : "Another pull request or signature updated this commit while the check was publishing. Please re-run the check or push again.",
              detailsUrl: defaultSignUrl,
            },
            appId,
          );
          publishedSuccess = false;
          const postReset = await getShaLeaseState(env.DB, targetSha);
          if (!postReset || postReset.leaseOwner !== leaseOwner) {
            if (await handleLostLeaseAfterWrite()) continue;
          }
          if (postReset!.rev !== rev) {
            racedAfterWrite = true;
            if (pass + 1 < MAX_EVAL_PASSES) continue;
            throw new GitHubError(503, "commit state changed concurrently during reset");
          }
          racedAfterWrite = false;
        }
        // Clear `pruneIfAbsentPr`'s hold for `targetSha` atomically while holding an unexpired lease.
        if (pruneIfAbsentPr !== null) {
          await clearPendingIfLeaseHeld(env.DB, pruneIfAbsentPr, targetSha, leaseOwner, deps.now(), rev);
        }
        const didRelease = await releaseShaLeaseIfUnchanged(env.DB, targetSha, leaseOwner, rev);
        if (didRelease) {
          released = true;
          if (scanIncomplete) throw new ScanIncompleteError();
          return { evaluatedFocus: false, focusConclusion: null, conclusion: null };
        }
        racedAfterWrite = true;
        if (pass + 1 < MAX_EVAL_PASSES) continue;
        throw new GitHubError(503, "commit state changed concurrently before lease release");
      }

      const focusEntry = focusPr !== null ? evaluated.find((item) => item.pull.number === focusPr) ?? null : null;
      const primary = focusEntry ?? evaluated[0]!;
      const blocked = evaluated.filter((item) => item.evaluation.conclusion !== "success");
      const covered = evaluated.filter((item) => item.evaluation.conclusion === "success");

      let checkConclusion: "success" | "action_required" = blocked.length > 0 ? "action_required" : "success";
      let checkTitle = primary.text.title;
      let checkSummary = primary.text.summary;
      const incompleteBlock = checkConclusion === "success" && scanIncomplete;
      if (primary.evaluation.conclusion === "success" && blocked.length > 0) {
        checkConclusion = "action_required";
        checkTitle = "Shared commit blocked by another pull request";
        const refs = blocked.map((item) => `#${item.pull.number}`).join(", ");
        checkSummary = `Pull request #${primary.pull.number} is covered, but this commit is shared with open pull request(s) ${refs} that have not passed the Velvet CLA check.`;
      } else if (incompleteBlock) {
        // Never publish a false `success` if the open-PR list scan was truncated or incomplete
        // and could have missed an unsigned sibling sharing `targetSha`.
        checkConclusion = "action_required";
        checkTitle = "Open pull request scan incomplete — verification required";
        checkSummary = `Pull request #${primary.pull.number} is covered, but the open pull request scan for this commit was incomplete. Please re-run the check once open pull requests settle.`;
      }
      const signUrl = `${origin}/cla?pr=${primary.pull.number}`;
      const blockingIds = [...new Set(blocked.flatMap((item) => item.evaluation.unsigned.map((person) => person.id)))];

      // Pre-publish fence: verify we still hold the exclusive lease, `rev` has not moved,
      // and no blocking contributor signed after we evaluated.
      const pre = await ensureStillOwnsLease();
      const signedBefore = blockingIds.length > 0 ? (await signedIds(env.DB, blockingIds, version)).size > 0 : false;
      if (pre.rev !== rev || signedBefore) {
        if (pass + 1 < MAX_EVAL_PASSES) continue;
        throw new GitHubError(503, "pull request state changed concurrently before check publication");
      }

      await api.publishCheckRun(
        { headSha: targetSha, conclusion: checkConclusion, title: checkTitle, summary: checkSummary, detailsUrl: signUrl },
        appId,
      );
      publishedSuccess = checkConclusion === "success";

      // Post-publish fence: if our lease expired during `publishCheckRun`, immediately heal via
      // atomic re-acquire (if successor released) or rev-bump (if successor is still active).
      const post = await getShaLeaseState(env.DB, targetSha);
      if (!post || post.leaseOwner !== leaseOwner) {
        if (await handleLostLeaseAfterWrite()) continue;
      }
      const signedAfter = blockingIds.length > 0 ? (await signedIds(env.DB, blockingIds, version)).size > 0 : false;
      if (post!.rev !== rev || signedAfter) {
        // Record the post-write race BEFORE retrying so if a subsequent pass fails before
        // publishing, `catch` still fails closed and overwrites any stale predecessor `success`.
        racedAfterWrite = true;
        if (pass + 1 < MAX_EVAL_PASSES) continue;
        throw new GitHubError(503, "pull request state changed concurrently during check publication");
      }
      racedAfterWrite = false;

      // Clear holds strictly for `[targetSha]` atomically fenced by `(leaseOwner, leaseUntil, rev)`.
      const clearedCovered = new Set<number>();
      if (pruneIfAbsentPr !== null && !evaluated.some((item) => item.pull.number === pruneIfAbsentPr)) {
        await clearPendingIfLeaseHeld(env.DB, pruneIfAbsentPr, targetSha, leaseOwner, deps.now(), rev);
      }
      if (!incompleteBlock) {
        for (const item of covered) {
          const cleared = await clearPendingIfLeaseHeld(env.DB, item.pull.number, targetSha, leaseOwner, deps.now(), rev);
          if (cleared > 0) clearedCovered.add(item.pull.number);
        }
      }

      // Atomically release the lease ONLY IF `rev` is still `rev` — zero race window between
      // checking `rev` and releasing mutual exclusion.
      const didRelease = await releaseShaLeaseIfUnchanged(env.DB, targetSha, leaseOwner, rev);
      if (!didRelease) {
        racedAfterWrite = true;
        if (pass + 1 < MAX_EVAL_PASSES) continue;
        throw new GitHubError(503, "pull request state changed concurrently before lease release");
      }
      released = true;

      if (incompleteBlock) {
        throw new ScanIncompleteError();
      }

      for (const item of covered) {
        const hadComment = clearedCovered.has(item.pull.number) || (await getPrComment(env.DB, item.pull.number))?.comment_id != null;
        if (hadComment) await syncPrComment(env, deps, api, item.pull.number, appId, item.text.comment, false);
      }
      for (const item of blocked) {
        await syncPrComment(env, deps, api, item.pull.number, appId, item.text.comment, true);
      }

      return {
        evaluatedFocus: focusEntry !== null,
        focusConclusion: focusEntry !== null ? checkConclusion : null,
        conclusion: checkConclusion,
      };
    }
    throw new GitHubError(503, "pull request evaluation exhausted retries");
  } catch (err) {
    // Always fail closed while we STILL hold an unexpired exclusive lease on `targetSha` whenever
    // we either published `success` or saw a post-publish race (even inside a recovery pass).
    // Gate only the nested post-fallback heal call with `allowCatchHeal` to bound recursion.
    if (publishedSuccess || racedAfterWrite) {
      try {
        const state = await getShaLeaseState(env.DB, targetSha);
        if (state && state.leaseOwner === leaseOwner && state.leaseUntil > deps.now()) {
          await api.publishCheckRun(
            {
              headSha: targetSha,
              conclusion: "action_required",
              title: "Concurrent pull request update — recheck required",
              summary: "Another pull request or signature updated this commit while the check was publishing. Please re-run the check or push again.",
              detailsUrl: defaultSignUrl,
            },
            appId,
          );
          const postFallback = await getShaLeaseState(env.DB, targetSha);
          if (!postFallback || postFallback.leaseOwner !== leaseOwner) {
            const healOwner = randomToken(16);
            const rec = await tryAcquireOrBumpShaLease(env.DB, targetSha, healOwner, deps.now() + SHA_LEASE_MS, deps.now());
            if (rec.acquired) {
              await releaseShaLease(env.DB, targetSha, healOwner);
              if (allowCatchHeal) {
                await evaluateSha(env, deps, api, targetSha, focusPr, installationId, origin, null, false);
              }
            }
          }
        }
      } catch {
        // Best-effort fail-closed reset / post-fallback heal; always propagate the original error.
      }
    }
    throw err;
  } finally {
    if (!released) {
      try {
        await releaseShaLease(env.DB, targetSha, leaseOwner);
      } catch {
        // Lease also auto-expires at `leaseUntil`.
      }
    }
  }
}

/**
 * Evaluates a live pull request (and every other open pull request sharing its head SHA) under a
 * per-SHA D1 mutual-exclusion lease. Every hold delete for an older/closed SHA runs under THAT
 * SHA's own lease (`pruneIfAbsentPr`), never deleting holds for a SHA that has become current again.
 */
export async function evaluateAndPublish(
  env: Env,
  deps: Deps,
  api: GitHubApi,
  pull: PullInfo,
  installationId: number,
  origin: string,
  supersededSha: string | null = null,
): Promise<PublishResult> {
  const pruneOldShas = async (shas: Iterable<string | null | undefined>, excludeSha?: string): Promise<void> => {
    const unique = [...new Set([...shas].filter((s): s is string => typeof s === "string" && s !== "" && s !== excludeSha))];
    for (const oldSha of unique) {
      await evaluateSha(env, deps, api, oldSha, null, installationId, origin, pull.number);
    }
  };

  const initial = await fetchConsistentPull(api, pull.number);
  if (!initial) {
    await pruneOldShas([pull.headSha, supersededSha]);
    return { pr: pull.number, conclusion: "closed" };
  }

  let targetSha = initial.pull.headSha;
  const observedShas = new Set<string>(pull.headSha ? [pull.headSha] : []);
  if (supersededSha) observedShas.add(supersededSha);
  for (let hop = 0; hop < 2; hop++) {
    observedShas.add(targetSha);
    const res = await evaluateSha(env, deps, api, targetSha, pull.number, installationId, origin);
    if (res.evaluatedFocus && res.focusConclusion !== null) {
      await pruneOldShas(observedShas, targetSha);
      return { pr: pull.number, conclusion: res.focusConclusion, headSha: targetSha };
    }
    // `targetSha` is fully reconciled and its lease is released; check where `pull.number` went.
    const next = await fetchConsistentPull(api, pull.number);
    if (!next) {
      await pruneOldShas(observedShas);
      return { pr: pull.number, conclusion: "closed" };
    }
    if (next.pull.headSha === targetSha) {
      throw new GitHubError(503, "pull request missing from open list while evaluating commit");
    }
    targetSha = next.pull.headSha;
  }

  throw new GitHubError(503, "pull request head moved repeatedly during evaluation");
}

/**
 * Handles a pull request closing: verifies live PR state on GitHub and reconciles both the live
 * SHA and payload SHA under each SHA's own exclusive D1 lease (`pruneIfAbsentPr = pull.number`).
 * Hold rows are cleared ONLY inside a SHA's lease if GitHub confirms the PR is absent from that SHA.
 */
export async function onPullClosed(
  env: Env,
  deps: Deps,
  api: GitHubApi,
  pull: PullInfo,
  installationId: number,
  origin: string,
): Promise<void> {
  const live = await api.getPull(pull.number);
  const shas = [...new Set([live.headSha, pull.headSha].filter((s) => s !== ""))];
  for (const sha of shas) {
    const focusPr = live.state === "open" && sha === live.headSha ? pull.number : null;
    await evaluateSha(env, deps, api, sha, focusPr, installationId, origin, pull.number);
  }
}

/**
 * Re-evaluates a commit SHA in response to a GitHub `check_run` `rerequested` webhook event.
 * Runs under the same per-SHA D1 mutual-exclusion lease as pull_request webhooks.
 */
export async function recheckSha(
  env: Env,
  deps: Deps,
  api: GitHubApi,
  headSha: string,
  focusPr: number | null,
  installationId: number,
  origin: string,
): Promise<{ headSha: string; conclusion: "success" | "action_required" | "none" }> {
  const res = await evaluateSha(env, deps, api, headSha, focusPr, installationId, origin);
  return { headSha, conclusion: res.conclusion ?? "none" };
}

export interface RecheckResult {
  pr: number;
  outcome: "success" | "action_required" | "closed" | "error";
}

/** After a signature lands, drain and re-evaluate every open pull request waiting on that person. */
export async function recheckPendingFor(env: Env, deps: Deps, userId: number, origin: string): Promise<RecheckResult[]> {
  const repo = repoOf(env);
  const tokens = new Map<number, string>();
  const results: RecheckResult[] = [];
  const seen = new Set<number>();
  let afterPr = 0;

  for (;;) {
    const rows = await pendingForUser(env.DB, userId, RECHECK_PAGE_SIZE, afterPr);
    if (rows.length === 0) break;
    for (const row of rows) {
      afterPr = Math.max(afterPr, row.pr_number);
      if (seen.has(row.pr_number)) continue;
      seen.add(row.pr_number);
      try {
        let token = tokens.get(row.installation_id);
        if (!token) {
          token = await createInstallationToken(deps, env, repo, row.installation_id);
          tokens.set(row.installation_id, token);
        }
        const api = new GitHubApi(deps, repo, token);
        const published = await evaluateAndPublish(
          env,
          deps,
          api,
          { number: row.pr_number, state: "open", headSha: row.head_sha, user: null, commitCount: null },
          row.installation_id,
          origin,
        );
        results.push({ pr: row.pr_number, outcome: published.conclusion });
      } catch {
        // The signature is already stored. The hold row stays, and the next push re-checks it.
        results.push({ pr: row.pr_number, outcome: "error" });
      }
    }
    if (rows.length < RECHECK_PAGE_SIZE) break;
  }
  return results;
}
