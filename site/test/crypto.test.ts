import assert from "node:assert/strict";
import { createVerify } from "node:crypto";
import { test } from "node:test";
import {
  base64UrlDecode,
  base64UrlEncode,
  constantTimeEqual,
  createAppJwt,
  hexDecode,
  hexEncode,
  hmacSha256,
  hmacVerify,
  randomToken,
  sha256Hex,
  signToken,
  verifyToken,
} from "../src/crypto.ts";
import { PRIVATE_KEY_PKCS1, PRIVATE_KEY_PKCS8, PUBLIC_KEY, START } from "./helpers.ts";

const SECRET = "unit-test-secret";
const EXP = Math.floor(START / 1000) + 60;

test("base64url and hex round-trip, and reject malformed input", () => {
  const bytes = new Uint8Array([0, 250, 251, 252, 253, 254, 255]);
  assert.deepEqual(base64UrlDecode(base64UrlEncode(bytes)), bytes);
  assert.ok(!/[+/=]/.test(base64UrlEncode(bytes)));
  assert.equal(base64UrlDecode("not base64!"), null);
  assert.deepEqual(hexDecode(hexEncode(bytes)), bytes);
  assert.equal(hexDecode("abc"), null);
  assert.equal(hexDecode("zz"), null);
});

test("known-answer vectors for SHA-256 and HMAC-SHA256", async () => {
  assert.equal(await sha256Hex("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
  // RFC 4231 test case 2.
  assert.equal(
    hexEncode(await hmacSha256("Jefe", "what do ya want for nothing?")),
    "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
  );
  const mac = await hmacSha256(SECRET, "payload");
  assert.equal(await hmacVerify(SECRET, "payload", mac), true);
  assert.equal(await hmacVerify(SECRET, "payload!", mac), false);
  assert.equal(await hmacVerify("other", "payload", mac), false);
  assert.equal(await hmacVerify(SECRET, "payload", mac.slice(0, 31)), false);
});

test("constantTimeEqual compares whole strings", () => {
  assert.equal(constantTimeEqual("abc", "abc"), true);
  assert.equal(constantTimeEqual("abc", "abd"), false);
  assert.equal(constantTimeEqual("abc", "abcd"), false);
  assert.equal(constantTimeEqual("", ""), true);
});

test("randomToken is long, URL-safe, and does not repeat", () => {
  const seen = new Set(Array.from({ length: 200 }, () => randomToken()));
  assert.equal(seen.size, 200);
  for (const token of seen) assert.match(token, /^[A-Za-z0-9_-]{43}$/);
});

test("a signed token verifies only with its key, purpose, and before expiry", async () => {
  const token = await signToken(SECRET, { typ: "cla-session", exp: EXP, id: 7 });
  assert.deepEqual(await verifyToken(SECRET, token, "cla-session", START), { typ: "cla-session", exp: EXP, id: 7 });
  assert.equal(await verifyToken("wrong-secret", token, "cla-session", START), null);
  assert.equal(await verifyToken(SECRET, token, "cla-state", START), null);
  assert.equal(await verifyToken(SECRET, token, "cla-session", EXP * 1000), null, "expires exactly at exp");
  assert.notEqual(await verifyToken(SECRET, token, "cla-session", EXP * 1000 - 1), null, "still valid one millisecond earlier");
  assert.equal(await verifyToken(SECRET, undefined, "cla-session", START), null);
  assert.equal(await verifyToken(SECRET, "", "cla-session", START), null);
});

test("a tampered or malformed token never verifies", async () => {
  const token = await signToken(SECRET, { typ: "cla-session", exp: EXP, id: 7 });
  const [body, mac] = token.split(".") as [string, string];
  const forged = base64UrlEncode(JSON.stringify({ typ: "cla-session", exp: EXP + 99999, id: 1 }));
  const unsigned = base64UrlEncode(JSON.stringify({ typ: "cla-session", exp: EXP, id: 1, alg: "none" }));
  for (const bad of [
    `${forged}.${mac}`,
    `${body}.`,
    `${body}`,
    `.${mac}`,
    `${body}.${mac}.extra`,
    `${body}.${mac.slice(0, -1)}`,
    `${body}.${base64UrlEncode(new Uint8Array(32))}`,
    `${unsigned}.`,
    `${body}x.${mac}`,
    "a.b",
  ]) {
    assert.equal(await verifyToken(SECRET, bad, "cla-session", START), null, bad.slice(0, 24));
  }
  // A correctly signed token must still carry a numeric expiry and the right purpose.
  const noExp = await signToken(SECRET, { typ: "cla-session" } as never);
  assert.equal(await verifyToken(SECRET, noExp, "cla-session", START), null);
  const notObject = `${base64UrlEncode("[1,2]")}.${base64UrlEncode(await hmacSha256(SECRET, base64UrlEncode("[1,2]")))}`;
  assert.equal(await verifyToken(SECRET, notObject, "cla-session", START), null);
});

test("the App JWT is valid RS256 from either key format GitHub or OpenSSL produces", async () => {
  for (const [label, pem] of [["pkcs8", PRIVATE_KEY_PKCS8], ["pkcs1", PRIVATE_KEY_PKCS1]] as const) {
    const jwt = await createAppJwt("424242", pem, START);
    const [header, payload, sig] = jwt.split(".") as [string, string, string];
    assert.deepEqual(JSON.parse(Buffer.from(header, "base64url").toString()), { alg: "RS256", typ: "JWT" }, label);
    const claims = JSON.parse(Buffer.from(payload, "base64url").toString());
    assert.equal(claims.iss, "424242");
    assert.equal(claims.iat, Math.floor(START / 1000) - 60, "backdated for clock drift");
    assert.equal(claims.exp, Math.floor(START / 1000) + 540);
    const verifier = createVerify("RSA-SHA256").update(`${header}.${payload}`);
    assert.equal(verifier.verify(PUBLIC_KEY, Buffer.from(sig, "base64url")), true, label);
  }
  // Secrets pasted through a dashboard often arrive with literal \n sequences.
  const escaped = PRIVATE_KEY_PKCS1.replace(/\n/g, "\\n");
  assert.ok((await createAppJwt("424242", escaped, START)).split(".").length === 3);
  await assert.rejects(createAppJwt("424242", "not a key", START));
});
