import type { Deps } from "./env.ts";

const SITEVERIFY_URL = "https://challenges.cloudflare.com/turnstile/v0/siteverify";

/** Server-side Turnstile check. Any transport, parse, or action mismatch counts as a failed challenge. */
export async function verifyTurnstile(
  deps: Deps,
  secret: string,
  token: string | undefined,
  ip: string,
  expectedAction?: string,
): Promise<boolean> {
  if (!token || token.length > 2048) return false;
  const body = new URLSearchParams({ secret, response: token });
  if (ip !== "unknown") body.set("remoteip", ip);
  try {
    const response = await deps.fetch(SITEVERIFY_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
    });
    if (!response.ok) return false;
    const result = (await response.json()) as { success?: unknown; action?: unknown };
    if (result.success !== true) return false;
    if (expectedAction !== undefined && result.action !== expectedAction) return false;
    return true;
  } catch {
    return false;
  }
}
