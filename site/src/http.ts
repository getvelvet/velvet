// Response helpers, cookies, and the security headers every HTML page carries.

const CSP = [
  "default-src 'none'",
  "base-uri 'none'",
  "frame-ancestors 'none'",
  "form-action 'self'",
  "img-src 'self' data:",
  "media-src 'self'",
  "style-src 'self'",
  "font-src 'self'",
  "connect-src 'self'",
  // Turnstile is the only third-party script and frame.
  "script-src 'self' https://challenges.cloudflare.com",
  "frame-src https://challenges.cloudflare.com",
].join("; ");

const SECURITY_HEADERS: Record<string, string> = {
  "Content-Security-Policy": CSP,
  "X-Content-Type-Options": "nosniff",
  "X-Frame-Options": "DENY",
  "Referrer-Policy": "strict-origin-when-cross-origin",
  "Strict-Transport-Security": "max-age=31536000; includeSubDomains",
  "Permissions-Policy": "camera=(), microphone=(), geolocation=(), interest-cohort=()",
};

export function htmlResponse(body: string, init: { status?: number; cacheControl?: string; headers?: Headers } = {}): Response {
  const headers = init.headers ?? new Headers();
  headers.set("Content-Type", "text/html; charset=utf-8");
  headers.set("Cache-Control", init.cacheControl ?? "no-store");
  for (const [name, value] of Object.entries(SECURITY_HEADERS)) headers.set(name, value);
  return new Response(body, { status: init.status ?? 200, headers });
}

export function jsonResponse(data: unknown, init: { status?: number; cacheControl?: string; headers?: Headers } = {}): Response {
  const headers = init.headers ?? new Headers();
  headers.set("Content-Type", "application/json; charset=utf-8");
  headers.set("Cache-Control", init.cacheControl ?? "no-store");
  headers.set("X-Content-Type-Options", "nosniff");
  return new Response(JSON.stringify(data), { status: init.status ?? 200, headers });
}

export function redirect(location: string, status: 302 | 303 = 302, headers: Headers = new Headers()): Response {
  headers.set("Location", location);
  headers.set("Cache-Control", "no-store");
  return new Response(null, { status, headers });
}

export function methodNotAllowed(allow: string): Response {
  return new Response("Method not allowed\n", {
    status: 405,
    headers: { Allow: allow, "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" },
  });
}

export function parseCookies(request: Request): Map<string, string> {
  const cookies = new Map<string, string>();
  const header = request.headers.get("Cookie");
  if (!header) return cookies;
  for (const part of header.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    const name = part.slice(0, eq).trim();
    // First occurrence wins, so a cookie injected later in the header cannot shadow ours.
    if (!cookies.has(name)) cookies.set(name, part.slice(eq + 1).trim());
  }
  return cookies;
}

/**
 * `__Host-` cookies are bound to this exact host over HTTPS: Secure, Path=/, no Domain.
 * HttpOnly keeps them from scripts and SameSite=Lax keeps them off cross-site POSTs.
 */
export function setCookie(headers: Headers, name: string, value: string, maxAgeSeconds: number): void {
  headers.append("Set-Cookie", `${name}=${value}; Path=/; Max-Age=${maxAgeSeconds}; HttpOnly; Secure; SameSite=Lax`);
}

export function clearCookie(headers: Headers, name: string): void {
  setCookie(headers, name, "", 0);
}

export function clientIp(request: Request): string {
  return request.headers.get("CF-Connecting-IP")?.trim() || "unknown";
}

export function wantsJson(request: Request): boolean {
  const accept = request.headers.get("Accept") ?? "";
  const contentType = request.headers.get("Content-Type") ?? "";
  return accept.includes("application/json") || contentType.includes("application/json");
}

/** A state-changing request must come from our own pages. Browsers always send Origin on POST. */
export function sameOrigin(request: Request, origin: string): boolean {
  const header = request.headers.get("Origin");
  if (header === null) {
    // Non-browser clients omit Origin; a browser cross-site POST never does.
    return request.headers.get("Sec-Fetch-Site") === null;
  }
  return header === origin || header === new URL(request.url).origin;
}

/**
 * Reads a request body into a single byte buffer, strictly bounded to `maxBytes`
 * UTF-8/raw bytes while streaming. Rejects oversized numeric Content-Length headers
 * immediately, ignores missing or invalid/NaN Content-Length headers (still
 * enforcing the stream byte cap), and cancels the underlying stream as soon as
 * cumulative bytes exceed `maxBytes`.
 */
export async function readBoundedBytes(request: Request, maxBytes: number): Promise<Uint8Array | null> {
  const rawLength = request.headers.get("Content-Length");
  if (rawLength !== null) {
    const trimmed = rawLength.trim();
    if (/^\d+$/.test(trimmed) && Number(trimmed) > maxBytes) {
      await request.body?.cancel().catch(() => {});
      return null;
    }
  }

  if (request.body === null) {
    return new Uint8Array(0);
  }

  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (!value || value.byteLength === 0) continue;
      if (total + value.byteLength > maxBytes) {
        await reader.cancel().catch(() => {});
        return null;
      }
      chunks.push(value);
      total += value.byteLength;
    }
  } finally {
    reader.releaseLock();
  }

  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0]!;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

/** Reads a JSON object or a form body into flat string lists, bounded in UTF-8 bytes. */
export async function readBody(request: Request, maxBytes = 16 * 1024): Promise<Map<string, string[]> | null> {
  const raw = await readBoundedBytes(request, maxBytes);
  if (raw === null) return null;
  const text = new TextDecoder().decode(raw);
  const fields = new Map<string, string[]>();
  const push = (key: string, value: unknown) => {
    if (typeof value === "string" || typeof value === "number" || typeof value === "boolean") {
      fields.set(key, [...(fields.get(key) ?? []), String(value)]);
    }
  };
  const contentType = request.headers.get("Content-Type") ?? "";
  if (contentType.includes("application/json")) {
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch {
      return null;
    }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return null;
    for (const [key, value] of Object.entries(parsed)) {
      if (Array.isArray(value)) for (const item of value) push(key, item);
      else push(key, value);
    }
    return fields;
  }
  for (const [key, value] of new URLSearchParams(text)) push(key, value);
  return fields;
}

export function field(fields: Map<string, string[]>, name: string): string | undefined {
  return fields.get(name)?.[0];
}

/** A pull request number from untrusted input: a positive integer, nothing else. */
export function parsePrNumber(value: string | null | undefined): number | null {
  if (value === null || value === undefined || !/^[1-9]\d{0,8}$/.test(value)) return null;
  return Number(value);
}
