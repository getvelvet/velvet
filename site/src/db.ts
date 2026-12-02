// Every SQL statement the Worker runs. All values are bound; nothing is interpolated.

import type { D1Like } from "./env.ts";

export interface SignatureRow {
  github_user_id: number;
  github_login: string;
  cla_version_sha: string;
  signed_at: string;
  pr_number: number | null;
}

export interface PendingRow {
  pr_number: number;
  github_user_id: number;
  github_login: string;
  head_sha: string;
  installation_id: number;
  reason: string;
}

export const FEATURE_KEYS = ["tvos", "play_store", "media_adapters", "cloud_relay"] as const;
export type FeatureKey = (typeof FEATURE_KEYS)[number];
export type FeatureCounts = Record<FeatureKey, number>;

export function isFeatureKey(value: string): value is FeatureKey {
  return (FEATURE_KEYS as readonly string[]).includes(value);
}

// ---- CLA signatures ----------------------------------------------------------------------

export async function getSignature(db: D1Like, userId: number, version: string): Promise<SignatureRow | null> {
  return db
    .prepare(
      "SELECT github_user_id, github_login, cla_version_sha, signed_at, pr_number FROM cla_signatures WHERE github_user_id = ?1 AND cla_version_sha = ?2",
    )
    .bind(userId, version)
    .first<SignatureRow>();
}

/** Returns true when this call created the signature, false when the user had already signed this version. */
export async function insertSignature(
  db: D1Like,
  row: { userId: number; login: string; version: string; signedAt: string; prNumber: number | null; ipHash: string | null },
): Promise<boolean> {
  const existing = await getSignature(db, row.userId, row.version);
  if (existing) return false;
  await db
    .prepare(
      "INSERT INTO cla_signatures (github_user_id, github_login, cla_version_sha, signed_at, pr_number, ip_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (github_user_id, cla_version_sha) DO NOTHING",
    )
    .bind(row.userId, row.login, row.version, row.signedAt, row.prNumber, row.ipHash)
    .run();
  return true;
}

export async function signedIds(db: D1Like, ids: number[], version: string): Promise<Set<number>> {
  const signed = new Set<number>();
  for (let offset = 0; offset < ids.length; offset += 50) {
    const chunk = ids.slice(offset, offset + 50);
    const placeholders = chunk.map((_, index) => `?${index + 2}`).join(", ");
    const { results } = await db
      .prepare(`SELECT github_user_id FROM cla_signatures WHERE cla_version_sha = ?1 AND github_user_id IN (${placeholders})`)
      .bind(version, ...chunk)
      .all<{ github_user_id: number }>();
    for (const row of results) signed.add(Number(row.github_user_id));
  }
  return signed;
}

// ---- Held pull request checks ------------------------------------------------------------

export async function countPending(db: D1Like, prNumber: number): Promise<number> {
  const row = await db.prepare("SELECT COUNT(*) AS n FROM cla_pr_checks WHERE pr_number = ?1").bind(prNumber).first<{ n: number }>();
  return Number(row?.n ?? 0);
}

export async function clearPending(db: D1Like, prNumber: number): Promise<void> {
  await db.prepare("DELETE FROM cla_pr_checks WHERE pr_number = ?1").bind(prNumber).run();
}

/** Deletes hold rows for `prNumber` ONLY if they match one of `headShas`, never touching holds for a newer push. */
export async function clearPendingForShas(db: D1Like, prNumber: number, headShas: string[]): Promise<number> {
  const unique = [...new Set(headShas.filter((s) => s !== ""))];
  if (unique.length === 0) return 0;
  const placeholders = unique.map((_, index) => `?${index + 2}`).join(", ");
  const result = await db
    .prepare(`DELETE FROM cla_pr_checks WHERE pr_number = ?1 AND head_sha IN (${placeholders})`)
    .bind(prNumber, ...unique)
    .run();
  return Number(result?.meta?.changes ?? result?.changes ?? 0);
}

/**
 * Atomically deletes hold rows for `(prNumber, headSha)` ONLY IF `leaseOwner` STILL holds an
 * unexpired lease at `expectedRev` on `headSha`. An expired evaluator can never delete a
 * successor's fresh hold rows for the same SHA.
 */
export async function clearPendingIfLeaseHeld(
  db: D1Like,
  prNumber: number,
  headSha: string,
  leaseOwner: string,
  nowMs: number,
  expectedRev: number,
): Promise<number> {
  if (!headSha) return 0;
  const result = await db
    .prepare(
      "DELETE FROM cla_pr_checks WHERE pr_number = ?1 AND head_sha = ?2 AND EXISTS (SELECT 1 FROM cla_sha_revisions WHERE head_sha = ?2 AND lease_owner = ?3 AND lease_until > ?4 AND rev = ?5)",
    )
    .bind(prNumber, headSha, leaseOwner, nowMs, expectedRev)
    .run();
  return Number(result?.meta?.changes ?? result?.changes ?? 0);
}

/** Replaces the hold rows for one `(prNumber, headSha)` pair in a single transaction, never touching holds for other SHAs. */
export async function replacePending(
  db: D1Like,
  prNumber: number,
  rows: { userId: number; login: string; reason: string }[],
  headSha: string,
  installationId: number,
  createdAt: string,
): Promise<void> {
  const statements = [db.prepare("DELETE FROM cla_pr_checks WHERE pr_number = ?1 AND head_sha = ?2").bind(prNumber, headSha)];
  for (const row of rows) {
    statements.push(
      db
        .prepare(
          "INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT (pr_number, head_sha, github_user_id) DO UPDATE SET github_login = excluded.github_login, installation_id = excluded.installation_id, reason = excluded.reason",
        )
        .bind(prNumber, row.userId, row.login, headSha, installationId, row.reason, createdAt),
    );
  }
  await db.batch(statements);
}

/**
 * Atomically replaces hold rows for `(prNumber, headSha)` ONLY IF `leaseOwner` still holds an
 * unexpired lease at `expectedRev` on `headSha`. If the lease expired or `rev` moved, 0 rows are
 * deleted and 0 rows are inserted so an expired evaluator never overwrites a successor's holds.
 */
export async function replacePendingIfLeaseHeld(
  db: D1Like,
  prNumber: number,
  rows: { userId: number; login: string; reason: string }[],
  headSha: string,
  installationId: number,
  createdAt: string,
  leaseOwner: string,
  nowMs: number,
  expectedRev: number,
): Promise<void> {
  const statements = [
    db
      .prepare(
        "DELETE FROM cla_pr_checks WHERE pr_number = ?1 AND head_sha = ?2 AND EXISTS (SELECT 1 FROM cla_sha_revisions WHERE head_sha = ?2 AND lease_owner = ?3 AND lease_until > ?4 AND rev = ?5)",
      )
      .bind(prNumber, headSha, leaseOwner, nowMs, expectedRev),
  ];
  for (const row of rows) {
    statements.push(
      db
        .prepare(
          "INSERT INTO cla_pr_checks (pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 WHERE EXISTS (SELECT 1 FROM cla_sha_revisions WHERE head_sha = ?4 AND lease_owner = ?8 AND lease_until > ?9 AND rev = ?10) ON CONFLICT (pr_number, head_sha, github_user_id) DO UPDATE SET github_login = excluded.github_login, installation_id = excluded.installation_id, reason = excluded.reason",
        )
        .bind(prNumber, row.userId, row.login, headSha, installationId, row.reason, createdAt, leaseOwner, nowMs, expectedRev),
    );
  }
  await db.batch(statements);
}

export async function pendingForUser(db: D1Like, userId: number, limit: number, afterPr = 0): Promise<PendingRow[]> {
  const { results } = await db
    .prepare(
      "SELECT pr_number, github_user_id, github_login, head_sha, installation_id, reason FROM cla_pr_checks WHERE github_user_id = ?1 AND pr_number > ?2 ORDER BY pr_number LIMIT ?3",
    )
    .bind(userId, afterPr, limit)
    .all<PendingRow>();
  return results;
}

export async function getPrComment(
  db: D1Like,
  prNumber: number,
): Promise<{ comment_id: number | null; body_hash: string | null; claimed_at: string } | null> {
  return db
    .prepare("SELECT comment_id, body_hash, claimed_at FROM cla_pr_comments WHERE pr_number = ?1")
    .bind(prNumber)
    .first<{ comment_id: number | null; body_hash: string | null; claimed_at: string }>();
}

/**
 * Atomically claims the right to POST the first CLA comment on `prNumber`.
 * Returns true for at most one concurrent caller (or reclaims an abandoned claim older than `staleBefore`).
 */
export async function claimPrComment(db: D1Like, prNumber: number, claimedAt: string, staleBefore: string): Promise<boolean> {
  const inserted = await db
    .prepare("INSERT INTO cla_pr_comments (pr_number, comment_id, body_hash, claimed_at) VALUES (?1, NULL, NULL, ?2) ON CONFLICT (pr_number) DO NOTHING")
    .bind(prNumber, claimedAt)
    .run();
  const insertedChanges = Number(inserted?.meta?.changes ?? inserted?.changes ?? 0);
  if (insertedChanges > 0) return true;
  const reclaimed = await db
    .prepare("UPDATE cla_pr_comments SET claimed_at = ?2 WHERE pr_number = ?1 AND comment_id IS NULL AND claimed_at < ?3")
    .bind(prNumber, claimedAt, staleBefore)
    .run();
  return Number(reclaimed?.meta?.changes ?? reclaimed?.changes ?? 0) > 0;
}

export async function recordPrComment(
  db: D1Like,
  prNumber: number,
  commentId: number,
  bodyHash: string,
  claimedAt: string,
): Promise<void> {
  await db
    .prepare(
      "INSERT INTO cla_pr_comments (pr_number, comment_id, body_hash, claimed_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (pr_number) DO UPDATE SET comment_id = excluded.comment_id, body_hash = excluded.body_hash, claimed_at = excluded.claimed_at",
    )
    .bind(prNumber, commentId, bodyHash, claimedAt)
    .run();
}

export async function releasePrCommentClaim(db: D1Like, prNumber: number): Promise<void> {
  await db.prepare("DELETE FROM cla_pr_comments WHERE pr_number = ?1 AND comment_id IS NULL").bind(prNumber).run();
}

export async function deletePrComment(db: D1Like, prNumber: number): Promise<void> {
  await db.prepare("DELETE FROM cla_pr_comments WHERE pr_number = ?1").bind(prNumber).run();
}

export interface ShaLeaseState {
  rev: number;
  leaseOwner: string | null;
  leaseUntil: number;
}

export async function bumpShaRevision(db: D1Like, headSha: string): Promise<number> {
  const row = await db
    .prepare(
      "INSERT INTO cla_sha_revisions (head_sha, rev, lease_owner, lease_until) VALUES (?1, 1, NULL, 0) ON CONFLICT (head_sha) DO UPDATE SET rev = rev + 1 RETURNING rev",
    )
    .bind(headSha)
    .first<{ rev: number }>();
  return Number(row?.rev ?? 1);
}

/**
 * Single-statement atomic lease acquisition OR revision bump:
 * - If no active lease exists (or `lease_until <= nowMs`), acquires the lease and bumps `rev` (`acquired: true`).
 * - If another Worker holds an unexpired lease, leaves `lease_owner` intact and atomically bumps `rev`
 *   in the same statement (`acquired: false`), guaranteeing zero race gap between failing to acquire
 *   and signaling the active holder to re-evaluate before releasing.
 */
export async function tryAcquireOrBumpShaLease(
  db: D1Like,
  headSha: string,
  owner: string,
  leaseUntilMs: number,
  nowMs: number,
): Promise<{ acquired: boolean; rev: number }> {
  const row = await db
    .prepare(
      "INSERT INTO cla_sha_revisions (head_sha, rev, lease_owner, lease_until) VALUES (?1, 1, ?2, ?3) ON CONFLICT (head_sha) DO UPDATE SET rev = rev + 1, lease_owner = CASE WHEN cla_sha_revisions.lease_owner IS NULL OR cla_sha_revisions.lease_until <= ?4 THEN excluded.lease_owner ELSE cla_sha_revisions.lease_owner END, lease_until = CASE WHEN cla_sha_revisions.lease_owner IS NULL OR cla_sha_revisions.lease_until <= ?4 THEN excluded.lease_until ELSE cla_sha_revisions.lease_until END RETURNING rev, lease_owner",
    )
    .bind(headSha, owner, leaseUntilMs, nowMs)
    .first<{ rev: number; lease_owner: string | null }>();
  return {
    acquired: row?.lease_owner === owner,
    rev: Number(row?.rev ?? 1),
  };
}

/** Atomically bumps `rev` and extends `lease_until` ONLY if `owner` still holds the lease. */
export async function refreshShaLease(
  db: D1Like,
  headSha: string,
  owner: string,
  leaseUntilMs: number,
): Promise<number | null> {
  const row = await db
    .prepare(
      "UPDATE cla_sha_revisions SET rev = rev + 1, lease_until = ?3 WHERE head_sha = ?1 AND lease_owner = ?2 RETURNING rev",
    )
    .bind(headSha, owner, leaseUntilMs)
    .first<{ rev: number }>();
  return row ? Number(row.rev) : null;
}

export async function getShaLeaseState(db: D1Like, headSha: string): Promise<ShaLeaseState | null> {
  const row = await db
    .prepare("SELECT rev, lease_owner, lease_until FROM cla_sha_revisions WHERE head_sha = ?1")
    .bind(headSha)
    .first<{ rev: number; lease_owner: string | null; lease_until: number }>();
  if (!row) return null;
  return {
    rev: Number(row.rev),
    leaseOwner: row.lease_owner ?? null,
    leaseUntil: Number(row.lease_until ?? 0),
  };
}

/**
 * Atomically releases the lease ONLY if `owner` still holds it AND `rev` has not moved since
 * evaluation started. Returns true when released cleanly; false if a concurrent bump arrived.
 */
export async function releaseShaLeaseIfUnchanged(
  db: D1Like,
  headSha: string,
  owner: string,
  expectedRev: number,
): Promise<boolean> {
  const result = await db
    .prepare(
      "UPDATE cla_sha_revisions SET lease_owner = NULL, lease_until = 0 WHERE head_sha = ?1 AND lease_owner = ?2 AND rev = ?3",
    )
    .bind(headSha, owner, expectedRev)
    .run();
  return Number(result?.meta?.changes ?? result?.changes ?? 0) > 0;
}

/** Unconditionally releases the lease if `owner` still holds it (used in `finally`). */
export async function releaseShaLease(db: D1Like, headSha: string, owner: string): Promise<void> {
  await db
    .prepare("UPDATE cla_sha_revisions SET lease_owner = NULL, lease_until = 0 WHERE head_sha = ?1 AND lease_owner = ?2")
    .bind(headSha, owner)
    .run();
}

export async function getShaRevision(db: D1Like, headSha: string): Promise<number> {
  const row = await db.prepare("SELECT rev FROM cla_sha_revisions WHERE head_sha = ?1").bind(headSha).first<{ rev: number }>();
  return Number(row?.rev ?? 0);
}

export async function bumpShaRevisionsForUser(db: D1Like, userId: number): Promise<void> {
  const { results } = await db
    .prepare("SELECT DISTINCT head_sha FROM cla_pr_checks WHERE github_user_id = ?1")
    .bind(userId)
    .all<{ head_sha: string }>();
  for (const row of results) {
    if (row.head_sha) await bumpShaRevision(db, row.head_sha);
  }
}

export async function countPendingForShaExcluding(db: D1Like, headSha: string, excludePrs: number[]): Promise<number> {
  if (excludePrs.length === 0) {
    const row = await db.prepare("SELECT COUNT(*) AS n FROM cla_pr_checks WHERE head_sha = ?1").bind(headSha).first<{ n: number }>();
    return Number(row?.n ?? 0);
  }
  const placeholders = excludePrs.map((_, index) => `?${index + 2}`).join(", ");
  const row = await db
    .prepare(`SELECT COUNT(*) AS n FROM cla_pr_checks WHERE head_sha = ?1 AND pr_number NOT IN (${placeholders})`)
    .bind(headSha, ...excludePrs)
    .first<{ n: number }>();
  return Number(row?.n ?? 0);
}

// ---- Demand probe ------------------------------------------------------------------------

export async function featureCounts(db: D1Like): Promise<FeatureCounts> {
  const counts: FeatureCounts = { tvos: 0, play_store: 0, media_adapters: 0, cloud_relay: 0 };
  // Aggregates only. The email column is never selected by any query in this file.
  const { results } = await db
    .prepare("SELECT feature_key, COUNT(*) AS n FROM demand_votes GROUP BY feature_key")
    .all<{ feature_key: string; n: number }>();
  for (const row of results) if (isFeatureKey(row.feature_key)) counts[row.feature_key] = Number(row.n);
  return counts;
}

export async function upsertVote(db: D1Like, key: FeatureKey, voterHash: string, email: string | null, createdAt: string): Promise<void> {
  await db
    .prepare(
      "INSERT INTO demand_votes (feature_key, voter_hash, email, created_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (feature_key, voter_hash) DO UPDATE SET email = COALESCE(excluded.email, demand_votes.email)",
    )
    .bind(key, voterHash, email, createdAt)
    .run();
}

export async function deleteVote(db: D1Like, key: FeatureKey, voterHash: string): Promise<void> {
  await db.prepare("DELETE FROM demand_votes WHERE feature_key = ?1 AND voter_hash = ?2").bind(key, voterHash).run();
}

export async function votedKeys(db: D1Like, voterHash: string): Promise<FeatureKey[]> {
  const { results } = await db.prepare("SELECT feature_key FROM demand_votes WHERE voter_hash = ?1").bind(voterHash).all<{ feature_key: string }>();
  return results.map((row) => row.feature_key).filter(isFeatureKey);
}
