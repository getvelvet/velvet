// The demand probe: interest marks for future tracks (three offered; four keys stored). Counts go out; nothing else does.

import { hexEncode, hmacSha256 } from "./crypto.ts";
import { deleteVote, featureCounts, isFeatureKey, upsertVote, votedKeys, type FeatureKey } from "./db.ts";
import { siteOrigin, type Deps, type Env } from "./env.ts";
import { clientIp, field, jsonResponse, readBody, redirect, sameOrigin, wantsJson } from "./http.ts";
import { verifyTurnstile } from "./turnstile.ts";

const EMAIL = /^[^\s@<>"',;]{1,64}@[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?\.[A-Za-z]{2,24}$/;

export function normalizeEmail(value: string | undefined): string | null | "invalid" {
  const trimmed = (value ?? "").trim();
  if (trimmed === "") return null;
  if (trimmed.length > 254 || !EMAIL.test(trimmed)) return "invalid";
  return trimmed;
}

export async function handleProbeCounts(env: Env): Promise<Response> {
  return jsonResponse({ counts: await featureCounts(env.DB) }, { cacheControl: "public, max-age=15" });
}

export async function handleProbeVote(request: Request, env: Env, deps: Deps): Promise<Response> {
  const json = wantsJson(request);
  const fail = (error: string, status: number) => (json ? jsonResponse({ ok: false, error }, { status }) : redirect("/?probe=error#roadmap", 303));

  if (!sameOrigin(request, siteOrigin(env, request))) return fail("bad_origin", 403);

  // Without a secret salt an address hash could be reversed by brute force, so no vote is stored.
  const salt = env.IP_HASH_SALT || env.SESSION_SECRET;
  if (!salt) return fail("not_configured", 503);

  const fields = await readBody(request);
  if (!fields) return fail("invalid_body", 400);

  const requested = [...(fields.get("feature_key") ?? []), ...(fields.get("feature_keys") ?? [])];
  const keys = [...new Set(requested)];
  if (keys.length === 0 || keys.length > 4 || !keys.every(isFeatureKey)) return fail("invalid_feature", 400);

  const email = normalizeEmail(field(fields, "email"));
  if (email === "invalid") return fail("invalid_email", 400);

  const interested = field(fields, "interested") !== "false";
  const ip = clientIp(request);
  if (env.TURNSTILE_SECRET_KEY) {
    if (!(await verifyTurnstile(deps, env.TURNSTILE_SECRET_KEY, field(fields, "cf-turnstile-response"), ip, "probe"))) {
      return fail("turnstile", 403);
    }
  }

  const voterHash = hexEncode(await hmacSha256(salt, `probe-voter:${ip}`));
  const createdAt = new Date(deps.now()).toISOString();
  for (const key of keys as FeatureKey[]) {
    if (interested) await upsertVote(env.DB, key, voterHash, email, createdAt);
    else await deleteVote(env.DB, key, voterHash);
  }

  if (!json) return redirect("/?probe=thanks#roadmap", 303);
  return jsonResponse({ ok: true, counts: await featureCounts(env.DB), voted: await votedKeys(env.DB, voterHash) });
}
