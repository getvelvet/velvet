import { test } from "node:test";
import assert from "node:assert/strict";
import { readBody, readBoundedBytes } from "../src/http.ts";
import { handleRequest } from "../src/index.ts";
import { createApp, bodyOf } from "./helpers.ts";

function chunkedStream(chunks: Uint8Array[], stats: { pulls: number; cancelled: boolean }): ReadableStream<Uint8Array> {
  let index = 0;
  return new ReadableStream<Uint8Array>({
    pull(controller) {
      stats.pulls += 1;
      if (index >= chunks.length) {
        controller.close();
        return;
      }
      controller.enqueue(chunks[index++]!);
    },
    cancel() {
      stats.cancelled = true;
    },
  });
}

function streamRequest(
  url: string,
  stream: ReadableStream<Uint8Array>,
  headers: Record<string, string> = {},
): Request {
  return new Request(url, {
    method: "POST",
    headers,
    body: stream,
    // Required by undici/Node fetch when passing a ReadableStream as Request body.
    duplex: "half",
  } as RequestInit);
}

test("readBoundedBytes streams multi-chunk bodies up to the exact byte limit without Content-Length", async () => {
  const stats = { pulls: 0, cancelled: false };
  const chunks = [
    new TextEncoder().encode("hello "),
    new TextEncoder().encode("world"),
  ];
  const req = streamRequest("https://getvelvet.tv/api/test", chunkedStream(chunks, stats));
  assert.equal(req.headers.get("Content-Length"), null);

  const bytes = await readBoundedBytes(req, 11);
  assert.ok(bytes);
  assert.equal(new TextDecoder().decode(bytes), "hello world");
  assert.equal(bytes.byteLength, 11);
  assert.equal(stats.cancelled, false);
});

test("readBoundedBytes cancels an oversized chunked stream immediately without buffering the rest", async () => {
  const stats = { pulls: 0, cancelled: false };
  const chunks = Array.from({ length: 100 }, () => new Uint8Array(64).fill(0x61));
  const req = streamRequest("https://getvelvet.tv/api/test", chunkedStream(chunks, stats));

  const bytes = await readBoundedBytes(req, 128);
  assert.equal(bytes, null);
  assert.equal(stats.cancelled, true);
  // First two chunks fit (128 bytes); the third exceeds 128 and cancels immediately.
  assert.ok(stats.pulls <= 4, `expected early stream cancellation, got ${stats.pulls} pulls`);
});

test("readBoundedBytes rejects oversized declared Content-Length before pulling any chunks", async () => {
  const stats = { pulls: 0, cancelled: false };
  const chunks = [new Uint8Array(1024).fill(0x61)];
  const req = streamRequest("https://getvelvet.tv/api/test", chunkedStream(chunks, stats), {
    "Content-Length": "1024",
  });

  const bytes = await readBoundedBytes(req, 128);
  assert.equal(bytes, null);
  assert.equal(stats.pulls, 0);
  assert.equal(stats.cancelled, true);
});

test("readBoundedBytes enforces the stream byte cap when Content-Length is NaN, negative, or malformed", async () => {
  for (const badHeader of ["NaN", "not-a-number", "-5", "10, 10", "1e9"]) {
    const overStats = { pulls: 0, cancelled: false };
    const overChunks = Array.from({ length: 20 }, () => new Uint8Array(64).fill(0x78));
    const overReq = streamRequest("https://getvelvet.tv/api/test", chunkedStream(overChunks, overStats), {
      "Content-Length": badHeader,
    });
    assert.equal(await readBoundedBytes(overReq, 100), null, `oversized body must fail for Content-Length: ${badHeader}`);
    assert.equal(overStats.cancelled, true, `stream must cancel for Content-Length: ${badHeader}`);
    assert.ok(overStats.pulls <= 3, `expected early abort for Content-Length: ${badHeader}, got ${overStats.pulls}`);

    const okStats = { pulls: 0, cancelled: false };
    const okReq = streamRequest(
      "https://getvelvet.tv/api/test",
      chunkedStream([new TextEncoder().encode("ok")], okStats),
      { "Content-Length": badHeader },
    );
    const bytes = await readBoundedBytes(okReq, 100);
    assert.ok(bytes, `small body within cap should still succeed for Content-Length: ${badHeader}`);
    assert.equal(new TextDecoder().decode(bytes), "ok");
  }
});

test("readBody enforces exact UTF-8 byte length rather than UTF-16 code-unit length", async () => {
  // '{"v":"ééé"}' is 11 UTF-16 code units, but 14 UTF-8 bytes (each 'é' is 2 UTF-8 bytes).
  const payload = JSON.stringify({ v: "ééé" });
  assert.equal(payload.length, 11);
  assert.equal(new TextEncoder().encode(payload).byteLength, 14);

  const exactReq = new Request("https://getvelvet.tv/api/test", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: payload,
  });
  const exact = await readBody(exactReq, 14);
  assert.ok(exact);
  assert.deepEqual(exact.get("v"), ["ééé"]);

  // Limit of 13 bytes is >= UTF-16 length (11) yet < UTF-8 byte length (14) -> must reject.
  const overReq = new Request("https://getvelvet.tv/api/test", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: payload,
  });
  assert.equal(await readBody(overReq, 13), null);

  // 4-byte UTF-8 emoji right at the boundary: '{"e":"🚀"}' is 10 UTF-16 units, 12 UTF-8 bytes.
  const emojiPayload = JSON.stringify({ e: "🚀" });
  assert.equal(emojiPayload.length, 10);
  assert.equal(new TextEncoder().encode(emojiPayload).byteLength, 12);

  const emojiExact = await readBody(
    new Request("https://getvelvet.tv/api/test", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: emojiPayload,
    }),
    12,
  );
  assert.ok(emojiExact);
  assert.deepEqual(emojiExact.get("e"), ["🚀"]);

  const emojiOver = await readBody(
    new Request("https://getvelvet.tv/api/test", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: emojiPayload,
    }),
    11,
  );
  assert.equal(emojiOver, null);
});

test("POST /api/github/webhook cancels oversized chunked and NaN Content-Length streams with 413", async () => {
  const app = createApp();

  for (const extraHeaders of [{}, { "Content-Length": "NaN" }] as Record<string, string>[]) {
    const stats = { pulls: 0, cancelled: false };
    // WEBHOOK_MAX_BYTES is 1 MiB; queue 40 x 64 KiB chunks (2.5 MiB total).
    const chunks = Array.from({ length: 40 }, () => new Uint8Array(64 * 1024).fill(0x20));
    const req = streamRequest("https://getvelvet.tv/api/github/webhook", chunkedStream(chunks, stats), {
      "Content-Type": "application/json",
      "X-GitHub-Event": "ping",
      ...extraHeaders,
    });

    const response = await handleRequest(req, app.env, app.deps);
    assert.equal(response.status, 413);
    assert.deepEqual(await bodyOf(response), { ok: false, error: "payload_too_large" });
    assert.equal(stats.cancelled, true);
    assert.ok(stats.pulls <= 18, `expected early abort after >1 MiB, got ${stats.pulls} pulls`);
  }
});
