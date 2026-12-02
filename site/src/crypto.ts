// Web Crypto helpers: HMAC, signed tokens for cookies, and the RS256 JWT a GitHub App
// authenticates with. Every comparison of a secret-derived value goes through
// crypto.subtle.verify or an equal-length XOR fold, never a short-circuiting string compare.

const encoder = new TextEncoder();
const decoder = new TextDecoder();

type Bytes = Uint8Array<ArrayBuffer>;

function toBytes(data: string | Uint8Array): Bytes {
  if (typeof data === "string") return encoder.encode(data) as Bytes;
  const copy = new Uint8Array(data.byteLength);
  copy.set(data);
  return copy;
}

export function base64UrlEncode(data: string | Uint8Array): string {
  const bytes = toBytes(data);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function base64UrlDecode(value: string): Bytes | null {
  if (!/^[A-Za-z0-9_-]*$/.test(value) || value.length % 4 === 1) return null;
  const padded = value.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (value.length % 4)) % 4);
  try {
    const binary = atob(padded);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    return bytes;
  } catch {
    return null;
  }
}

export function hexEncode(bytes: Uint8Array): string {
  let out = "";
  for (const byte of bytes) out += byte.toString(16).padStart(2, "0");
  return out;
}

export function hexDecode(value: string): Bytes | null {
  if (value.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(value)) return null;
  const bytes = new Uint8Array(value.length / 2);
  for (let i = 0; i < bytes.length; i++) bytes[i] = parseInt(value.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}

export function randomToken(byteLength = 32): string {
  const bytes = new Uint8Array(byteLength);
  crypto.getRandomValues(bytes);
  return base64UrlEncode(bytes);
}

async function hmacKey(secret: string, usage: "sign" | "verify") {
  return crypto.subtle.importKey("raw", toBytes(secret), { name: "HMAC", hash: "SHA-256" }, false, [usage]);
}

export async function hmacSha256(secret: string, data: string | Uint8Array): Promise<Bytes> {
  const signature = await crypto.subtle.sign("HMAC", await hmacKey(secret, "sign"), toBytes(data));
  return new Uint8Array(signature);
}

/** Constant-time HMAC-SHA256 check (crypto.subtle.verify does the comparison). */
export async function hmacVerify(secret: string, data: string | Uint8Array, signature: Uint8Array): Promise<boolean> {
  return crypto.subtle.verify("HMAC", await hmacKey(secret, "verify"), toBytes(signature), toBytes(data));
}

export async function sha256Hex(data: string | Uint8Array): Promise<string> {
  return hexEncode(new Uint8Array(await crypto.subtle.digest("SHA-256", toBytes(data))));
}

/** Compares two strings without leaking where they differ. Length is not secret here. */
export function constantTimeEqual(a: string, b: string): boolean {
  const left = toBytes(a);
  const right = toBytes(b);
  if (left.length !== right.length) return false;
  let diff = 0;
  for (let i = 0; i < left.length; i++) diff |= left[i]! ^ right[i]!;
  return diff === 0;
}

// ---- Signed tokens ---------------------------------------------------------------------
// `<base64url(JSON)>.<base64url(HMAC-SHA256)>`. The payload carries its purpose (`typ`) and
// an expiry (`exp`, seconds), so a sign-in state token can never pass as a session.

export interface TokenClaims {
  typ: string;
  exp: number;
}

export async function signToken<T extends TokenClaims>(secret: string, claims: T): Promise<string> {
  const body = base64UrlEncode(JSON.stringify(claims));
  return `${body}.${base64UrlEncode(await hmacSha256(secret, body))}`;
}

export async function verifyToken<T extends TokenClaims>(
  secret: string,
  token: string | undefined,
  typ: string,
  nowMs: number,
): Promise<T | null> {
  if (!token) return null;
  const dot = token.indexOf(".");
  if (dot <= 0 || dot !== token.lastIndexOf(".")) return null;
  const body = token.slice(0, dot);
  const signature = base64UrlDecode(token.slice(dot + 1));
  if (!signature || signature.length !== 32) return null;
  if (!(await hmacVerify(secret, body, signature))) return null;
  const decoded = base64UrlDecode(body);
  if (!decoded) return null;
  let claims: unknown;
  try {
    claims = JSON.parse(decoder.decode(decoded));
  } catch {
    return null;
  }
  if (typeof claims !== "object" || claims === null) return null;
  const candidate = claims as Partial<TokenClaims>;
  if (candidate.typ !== typ || typeof candidate.exp !== "number") return null;
  if (candidate.exp * 1000 <= nowMs) return null;
  return claims as T;
}

// ---- GitHub App JWT (RS256) ------------------------------------------------------------

function derLength(length: number): number[] {
  if (length < 0x80) return [length];
  const bytes: number[] = [];
  for (let rest = length; rest > 0; rest >>>= 8) bytes.unshift(rest & 0xff);
  return [0x80 | bytes.length, ...bytes];
}

/** Wraps a PKCS#1 RSAPrivateKey in the PKCS#8 PrivateKeyInfo envelope Web Crypto imports. */
function pkcs1ToPkcs8(pkcs1: Uint8Array): Bytes {
  // version 0, AlgorithmIdentifier { rsaEncryption, NULL }
  const prefix = [0x02, 0x01, 0x00, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
  const octets = [0x04, ...derLength(pkcs1.length)];
  const bodyLength = prefix.length + octets.length + pkcs1.length;
  const header = [0x30, ...derLength(bodyLength)];
  const out = new Uint8Array(header.length + bodyLength);
  out.set(header, 0);
  out.set(prefix, header.length);
  out.set(octets, header.length + prefix.length);
  out.set(pkcs1, header.length + prefix.length + octets.length);
  return out;
}

/** Accepts the PKCS#8 PEM Web Crypto wants, or the PKCS#1 PEM GitHub issues for Apps. */
export function privateKeyPemToPkcs8(pem: string): Bytes {
  // Secrets pasted on one line often carry literal "\n" sequences.
  const normalized = pem.replace(/\\n/g, "\n").trim();
  const match = /-----BEGIN ((?:RSA )?PRIVATE KEY)-----([\s\S]+?)-----END \1-----/.exec(normalized);
  if (!match) throw new Error("GITHUB_APP_PRIVATE_KEY is not a PEM private key");
  let binary: string;
  try {
    binary = atob(match[2]!.replace(/\s+/g, ""));
  } catch {
    throw new Error("GITHUB_APP_PRIVATE_KEY is not valid base64 PEM");
  }
  const der = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) der[i] = binary.charCodeAt(i);
  return match[1] === "RSA PRIVATE KEY" ? pkcs1ToPkcs8(der) : der;
}

/** A short-lived JWT that identifies the GitHub App itself (max lifetime GitHub allows is 10 min). */
export async function createAppJwt(appId: string, privateKeyPem: string, nowMs: number): Promise<string> {
  const key = await crypto.subtle.importKey(
    "pkcs8",
    privateKeyPemToPkcs8(privateKeyPem),
    { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const nowSec = Math.floor(nowMs / 1000);
  const header = base64UrlEncode(JSON.stringify({ alg: "RS256", typ: "JWT" }));
  // iat is backdated a minute to absorb clock drift between Cloudflare and GitHub.
  const payload = base64UrlEncode(JSON.stringify({ iat: nowSec - 60, exp: nowSec + 540, iss: appId }));
  const signingInput = `${header}.${payload}`;
  const signature = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", key, toBytes(signingInput));
  return `${signingInput}.${base64UrlEncode(new Uint8Array(signature))}`;
}
