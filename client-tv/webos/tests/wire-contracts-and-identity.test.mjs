import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const shellDir = path.resolve(__dirname, "../../web-shell");
const repoRoot = path.resolve(shellDir, "../..");

function readWasm(wasmName) {
  for (const candidate of [
    path.join(shellDir, "wasm", wasmName),
    path.join(repoRoot, "client-tv/engine/zig-out/web", wasmName),
  ]) {
    if (fs.existsSync(candidate)) return fs.readFileSync(candidate);
  }
  throw new Error(`Missing ${wasmName}. Build it first with: (cd client-tv/engine && zig build wasm)`);
}

const ABI = require(path.join(shellDir, "js/abi_layout.js"));
const { CoreHost } = require(path.join(shellDir, "js/core-host.js"));
const { CaptionsEngine } = require(path.join(shellDir, "js/captions.js"));
const {
  BrainClient,
  composeSearchHomeSnapshot,
  verifyIdentityProof,
  derEcdsaToP1363,
  hexToBytes,
  bytesToHex,
  adaptWorkUnitsToSeason,
  parseRetryAfter,
} = require(path.join(shellDir, "js/brain.js"));
const { StarfishPlayer } = require(path.join(shellDir, "js/player.js"));
require(path.join(shellDir, "js/source-rollback.js"));
require(path.join(shellDir, "../webos/js/platform.js"));
const {
  buildDeviceStatePayload,
  shouldYieldPlayhead,
  resolvePlaybackControlSeek,
  resolvePlaybackSeasonTarget,
  beginStreamResolve,
  commitStreamResolve,
  failStreamResolve,
  selectResolvedStream,
} = require(path.join(shellDir, "js/app.js"));

function makeMemoryStorage() {
  const store = new Map();
  return {
    getItem(k) { return store.has(k) ? store.get(k) : null; },
    setItem(k, v) { store.set(k, String(v)); },
    removeItem(k) { store.delete(k); },
    clear() { store.clear(); },
  };
}

function generateBrainKeypair() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("ec", { namedCurve: "P-256" });
  const spkiDer = publicKey.export({ format: "der", type: "spki" });
  // Last 65 bytes of P-256 SPKI DER are the uncompressed SEC1 point (0x04 || x || y).
  const rawPub = new Uint8Array(spkiDer.subarray(spkiDer.length - 65));
  assert.equal(rawPub.length, 65);
  assert.equal(rawPub[0], 0x04);
  const fingerprint = crypto.createHash("sha256").update(rawPub).digest("hex");
  return {
    privateKey,
    rawPub,
    pubHex: Buffer.from(rawPub).toString("hex"),
    fingerprint,
    signChallenge(nonceHex, requireAuth) {
      const nonce = Buffer.from(nonceHex, "hex");
      const msg = Buffer.concat([
        Buffer.from("velvet-brain-identity-v1\0", "utf8"),
        nonce,
        Buffer.from([requireAuth ? 1 : 0]),
      ]);
      const derSig = crypto.sign("sha256", msg, { key: privateKey, dsaEncoding: "der" });
      return {
        public_key: Buffer.from(rawPub).toString("hex"),
        signature: derSig.toString("hex"),
        require_auth: !!requireAuth,
      };
    },
  };
}

function installMockStorage() {
  const prevDesc = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    value: makeMemoryStorage(),
    configurable: true,
    writable: true,
  });
  return () => {
    if (prevDesc) Object.defineProperty(globalThis, "localStorage", prevDesc);
    else delete globalThis.localStorage;
  };
}

function withMockEnv(fetchImpl, fn) {
  const restoreStorage = installMockStorage();
  const prevFetch = globalThis.fetch;
  const prevWebSocket = globalThis.WebSocket;
  globalThis.fetch = fetchImpl;
  globalThis.WebSocket = class FakeWebSocket {
    constructor(url) {
      this.url = url;
      this.readyState = 1;
    }
    close() {}
    send() {}
  };
  return Promise.resolve()
    .then(fn)
    .finally(() => {
      restoreStorage();
      globalThis.fetch = prevFetch;
      globalThis.WebSocket = prevWebSocket;
    });
}

// ---------------- D4-02 (P0): WatchProgress.last_played RFC 3339 ----------------

test("D4-02: StarfishPlayer._reportProgress sends RFC 3339 last_played string (never Unix integer)", () => {
  const posted = [];
  const listeners = {};
  const fakeVideo = {
    currentTime: 325.5,
    duration: 1800,
    videoWidth: 1920, videoHeight: 1080,
    paused: false,
    style: {},
    addEventListener(name, cb) { listeners[name] = cb; },
  };
  const player = new StarfishPlayer({
    video: fakeVideo,
    brain: { postProgress: (body) => { posted.push(body); return Promise.resolve({}); } },
  });
  player.mediaId = "movie:438631";
  player.kind = "movie";
  player.title = "Dune";
  player.active = true;
  player.languages = {};
  listeners.playing();

  player._reportProgress(false, false, false);
  assert.equal(posted.length, 1);
  assert.equal(typeof posted[0].last_played, "string");
  assert.match(
    posted[0].last_played,
    /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/,
    "last_played must be RFC 3339 UTC timestamp",
  );
  assert.ok(!Number.isNaN(Date.parse(posted[0].last_played)));
});

test("Radar sees actual LG playback time rather than the resumed position or a paused seek", () => {
  const reports = [];
  const handlers = {};
  const video = { currentTime: 700, duration: 1800, paused: false, style: {},
    videoWidth: 1920, videoHeight: 1080,
    addEventListener(name, cb) { handlers[name] = cb; } };
  const player = new StarfishPlayer({ video,
    brain: { postProgress: body => reports.push(body) } });
  Object.assign(player, { mediaId: "movie:42", active: true, buffering: false, _lastTickPos: 700, languages: {} });
  handlers.playing();
  const advance = seconds => {
    for (let i = 0; i < seconds; i++) { video.currentTime++; handlers.timeupdate(); }
  };
  advance(15);
  player._reportProgress(false, false);
  advance(12);
  video.paused = true;
  handlers.pause();
  player.seekTo(757);
  handlers.timeupdate();
  player._reportProgress(true, false);
  assert.deepEqual(reports.map(r => r.watched_secs), [15, 27, 27]);
  assert.equal(reports.at(-1).position_secs, 757);
  video.paused = false;
  advance(2);
  video.currentTime += 0.875;
  handlers.timeupdate();
  video.currentTime += 0.1875;
  player.stop();
  assert.equal(reports.at(-1).watched_secs, 30.0625);
});

// ---------------- D4-04 (WS wire contracts) ----------------

test("D4-04: buildDeviceStatePayload matches velvet_proto::RemoteEvent::DeviceState when idle and playing", () => {
  const profile = { device_id: "webos-lr", name: "LG OLED", audio_output: "hdmi_earc" };

  const idle = buildDeviceStatePayload({ deviceProfile: profile, player: { active: false }, isSearch: false });
  assert.deepEqual(idle, {
    type: "device_state",
    device_id: "webos-lr",
    device_name: "LG OLED",
    screen: "browse",
    now_playing: null,
  });
  assert.equal("telemetry" in idle, false, "idle device_state must omit telemetry");

  const search = buildDeviceStatePayload({ deviceProfile: profile, player: { active: false }, isSearch: true });
  assert.equal(search.screen, "search");

  const special = buildDeviceStatePayload({
    deviceProfile: profile, containerSeason: 2,
    player: { active: true, mediaId: "series:1399", season: 0, episode: 1 },
  });
  assert.equal(special.now_playing.season, 0);
  assert.equal(special.now_playing.display_season, 2);

  const playing = buildDeviceStatePayload({
    deviceProfile: profile,
    player: {
      active: true,
      mediaId: "series:1399",
      title: "Dune: Prophecy",
      badge: "4K · HDR10 · HEVC",
      playbackId: "pb-42",
      season: 1,
      episode: 2,
      video: { currentTime: 412.5, duration: 3600, paused: false },
      getTelemetry: () => ({ width: 3840, height: 2160, dropped_frames: 3 }),
    },
    isSearch: false,
  });
  assert.equal(playing.type, "device_state");
  assert.equal(playing.device_id, "webos-lr");
  assert.equal(playing.device_name, "LG OLED");
  assert.equal(playing.screen, "player");
  assert.deepEqual(playing.now_playing, {
    media_id: "series:1399",
    title: "Dune: Prophecy",
    subtitle: null,
    position_secs: 412.5,
    duration_secs: 3600,
    paused: false,
    stream_badge: "4K · HDR10 · HEVC",
    playback_id: "pb-42",
    season: 1,
    episode: 2,
  });
  assert.equal(playing.telemetry.width, 3840);
  assert.equal(playing.telemetry.height, 2160);
  assert.equal(playing.telemetry.dropped_frames, 3);
  assert.equal(playing.telemetry.audio_output, "hdmi_earc");
  assert.match(playing.telemetry.updated_at, /^\d{4}-\d{2}-\d{2}T/);
});

test("D4-04: shouldYieldPlayhead checks owner_device (not device_id), prev_playback_id, viewer_id, and media_id", () => {
  const player = { active: true, mediaId: "movie:10", playbackId: "pb-mine" };

  // Another TV owns it -> yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:10",
    owner_device: "other-tv",
    playback_id: "pb-other",
    prev_playback_id: "pb-mine",
  }, "my-webos", player), true);

  // Phone/browser took it (owner_device is null/absent) -> yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:10",
    owner_device: null,
    playback_id: "pb-phone",
    prev_playback_id: "pb-mine",
  }, "my-webos", player), true);

  // We own it -> do NOT yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:10",
    owner_device: "my-webos",
    playback_id: "pb-new",
    prev_playback_id: "pb-mine",
  }, "my-webos", player), false);

  // Different lease replaced -> do NOT yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:10",
    owner_device: "other-tv",
    playback_id: "pb-other",
    prev_playback_id: "pb-someone-else",
  }, "my-webos", player), false);

  // Fresh named-viewer play (viewer_id present, prev_playback_id absent) -> do NOT yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:10",
    owner_device: "other-tv",
    playback_id: "pb-other",
    viewer_id: "viewer:sam",
  }, "my-webos", player), false);

  // Different title -> do NOT yield
  assert.equal(shouldYieldPlayhead({
    media_id: "movie:99",
    owner_device: "other-tv",
    playback_id: "pb-other",
  }, "my-webos", player), false);
});

test("D4-04: resolvePlaybackControlSeek reads ev.seek_secs (not ev.secs)", () => {
  assert.equal(resolvePlaybackControlSeek({ action: "seek", seek_secs: 642.5 }, 100), 642.5);
  assert.equal(resolvePlaybackControlSeek({ action: "seek", secs: 642.5 }, 100), null);
  assert.equal(resolvePlaybackControlSeek({ action: "seek", seek_secs: 30, relative: true }, 100), 130);
});

// ---------------- D4-05 + V3-01 + V4-01 (REST wire contracts) ----------------

test("D4-05 / V3-01 / V4-01: BrainClient REST calls match Brain routes and serde structs", async () => {
  const calls = [];
  await withMockEnv(async (url, opts) => {
    const body = opts && opts.body ? JSON.parse(opts.body) : null;
    calls.push({ url, method: (opts && opts.method) || "GET", headers: (opts && opts.headers) || {}, body });
    if (url.endsWith("/api/v1/history/remove")) {
      return { ok: true, status: 200, text: async () => JSON.stringify({ removal_id: "rm-99", media_id: "movie:1", removed_rows: 1 }) };
    }
    if (url.endsWith("/api/v1/history/restore")) {
      return { ok: true, status: 200, text: async () => JSON.stringify({ removal_id: "rm-99", media_id: "movie:1", restored_rows: 1, latest_progress: null }) };
    }
    if (url.includes("/api/v1/works/by-media/")) {
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify({
          work_id: 42,
          active_work_id: 42,
          item: { id: "al:154587", kind: "anime", title: "Frieren" },
          spine: [
            { work_id: 42, anilist_id: 154587, title: "Frieren", label: "Season 1", episode_count: 28 },
            { work_id: 43, anilist_id: 182255, title: "Frieren S2", label: "Season 2", episode_count: 12 },
          ],
          units: [{ work_id: 42, unit: 1, title: "The Journey's End", is_aired: true }],
          total_units: 1,
        }),
      };
    }
    if (url.includes("/api/v1/works/43/units")) {
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify({
          work_id: 43,
          total: 2,
          units: [
            { work_id: 43, unit: 1, title: "Ep 1", is_aired: true },
            { work_id: 43, unit: 2, title: "Ep 2", is_aired: true },
          ],
        }),
      };
    }
    return { ok: true, status: 200, text: async () => JSON.stringify({ ok: true, segments: [] }) };
  }, async () => {
    const client = new BrainClient();
    client.baseUrl = "http://192.168.1.50:7420";
    client.deviceProfile = { device_id: "webos-1" };

    // 1. markWatched includes required kind & scope
    await client.markWatched({ media_id: "series:1399", watched: true, season: 1, episode: 2, title: "Dune" });
    let last = calls.at(-1);
    assert.equal(last.url, "http://192.168.1.50:7420/api/v1/watched");
    assert.deepEqual(last.body, {
      media_id: "series:1399",
      kind: "series",
      title: "Dune",
      watched: true,
      scope: "episode",
      season: 1,
      episode: 2,
    });

    // 2. remove_history + restoreHistory use removal_id
    const removed = await client.removeHistory("movie:1");
    assert.equal(removed.removal_id, "rm-99");
    await client.restoreHistory(removed.removal_id);
    last = calls.at(-1);
    assert.equal(last.url, "http://192.168.1.50:7420/api/v1/history/restore");
    assert.deepEqual(last.body, { removal_id: "rm-99" });

    // 3. getSegments uses canonical series/season/episode/segments & work timeline routes
    await client.getSegments("series:1399", 2, 5);
    assert.equal(calls.at(-1).url, "http://192.168.1.50:7420/api/v1/series/1399/season/2/episode/5/segments");
    await client.getSegments("al:154587", 1, 3, 42);
    assert.equal(calls.at(-1).url, "http://192.168.1.50:7420/api/v1/works/42/units/3/timeline");
    assert.equal(await client.getSegments("series:1399", 0, 1), null, "season 0 must skip segments route");

    // 4. postPlaybackOutcome sends `result` (never `status`)
    await client.postPlaybackOutcome({ media_id: "movie:1", playback_id: "pb-1", result: "ok", watched_secs: 120 });
    last = calls.at(-1);
    assert.equal(last.url, "http://192.168.1.50:7420/api/v1/playback/outcome");
    assert.equal(last.body.result, "ok");
    assert.equal("status" in last.body, false);

    // StarfishPlayer._sendOutcome also sends `result`
    const player = new StarfishPlayer({
      video: { duration: 3600, addEventListener() {} },
      brain: client,
    });
    player.mediaId = "movie:1";
    player.playbackId = "pb-2";
    player._sustainedSecs = 100;
    player._sendOutcome("decoder_error");
    await new Promise((r) => setTimeout(r, 5));
    last = calls.at(-1);
    assert.equal(last.body.result, "decoder_error");
    assert.equal("status" in last.body, false);

    // 5. getSubtitleSync uses ?id= (not ?playback_id=)
    await client.getSubtitleSync("sync-cap-123");
    assert.equal(calls.at(-1).url, "http://192.168.1.50:7420/api/v1/subtitles/sync?id=sync-cap-123");

    // 6. getWorkRaw without work_id uses /api/v1/works/by-media/{media_id}, and getWorkSeasonRaw pages the units endpoint
    const workRaw = await client.getWorkRaw({ mediaId: "al:154587" });
    assert.equal(calls.at(-1).url, "http://192.168.1.50:7420/api/v1/works/by-media/al%3A154587?inline_specials=1&split_specials=1");
    const workObj = JSON.parse(workRaw);
    assert.equal(workObj.work_native, true);
    assert.equal(workObj.item.id, "al:154587");
    assert.equal(workObj.seasons.length, 2);

    client.ownedOnly = true;
    await client.getSeriesRaw(77);
    assert.ok(calls.at(-1).url.endsWith("/series/77?inline_specials=1&owned_only=1"));
    await client.getSeasonRaw(77, 2);
    assert.ok(calls.at(-1).url.endsWith("/series/77/season/2?inline_specials=1&owned_only=1"));
    await client.getWorkRaw(42);
    assert.ok(calls.at(-1).url.endsWith("/works/42?inline_specials=1&split_specials=1&owned_only=1"));
    const seasonRaw = await client.getWorkSeasonRaw(43, 2, "al:154587", "Season 2");
    assert.equal(calls.at(-1).url, "http://192.168.1.50:7420/api/v1/works/43/units?inline_specials=1&split_specials=1&owned_only=1&from=1&limit=100");
    const seasonObj = JSON.parse(seasonRaw);
    assert.equal(seasonObj.media_id, "al:154587");
    assert.equal(seasonObj.tmdb_id, 0);
    assert.equal(seasonObj.season, 2);
    assert.equal(seasonObj.name, "Season 2");
    assert.equal(seasonObj.episodes.length, 2);
    assert.equal(seasonObj.episodes[0].season, 2);
  });

  // Direct unit check of adaptWorkUnitsToSeason
  const adaptedSeason = JSON.parse(adaptWorkUnitsToSeason([{ unit: 4, title: "Part 2 Ep 4" }], 2, "al:10", "Cour 2"));
  assert.equal(adaptedSeason.episodes[0].season, 2);
  assert.equal(adaptedSeason.episodes[0].episode, 4);
  const special = JSON.parse(adaptWorkUnitsToSeason([
    { unit: 4, unit_kind: "special", display_season: 2 },
  ], 2, "al:10", "Cour 2")).episodes[0];
  assert.deepEqual([special.unit_kind, special.season, special.episode, special.display_season], ["special", 0, 4, 2]);
});

// ---------------- D4-06 (Zig core contracts) ----------------

test("D4-06: video_geometry, caption_safe_rect, load_playback_season, subtitle_timing, and brain_source match Zig", async () => {
  // 1. video_geometry sends { aspect, fit } and is accepted by live velvet_core.wasm
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 0);

  const fed = [];
  const fakeCore = {
    abi: ABI,
    feed(kind, json) {
      fed.push({ kind, parsed: JSON.parse(json) });
      assert.equal(host.feed(kind, json, 0), 0, "Zig core must accept video_geometry payload without error");
    },
  };
  const restoreStorage = installMockStorage();
  try {
    const player = new StarfishPlayer({
      video: { videoWidth: 3840, videoHeight: 1600, style: {}, addEventListener() {} },
      core: fakeCore,
    });
    player.mediaId = "movie:239";
    player._reportVideoGeometry();
    assert.equal(fed.length, 1);
    assert.equal(fed[0].kind, ABI.FeedKind.video_geometry);
    assert.deepEqual(fed[0].parsed, { aspect: 2.4, fit: "fit" });
    assert.equal("width" in fed[0].parsed, false);
    assert.equal("height" in fed[0].parsed, false);

    // 4. subtitle_timing accepts boolean cmd.original directly
    let lastOrig = null;
    const timingPlayer = new StarfishPlayer({
      video: { currentTime: 10, addEventListener() {} },
      captions: {
        useOriginalTiming: false,
        setOriginalTiming(orig) {
          this.useOriginalTiming = orig;
          lastOrig = orig;
          return Promise.resolve();
        },
      },
    });
    timingPlayer.setSubtitleTiming(true);
    assert.equal(lastOrig, true);
    timingPlayer.setSubtitleTiming(false);
    assert.equal(lastOrig, false);
  } finally {
    restoreStorage();
  }

  // 2. caption_safe_rect checks rect.hidden === true (not rect.visible === false)
  const container = { style: {}, setAttribute() {} };
  const cap = new CaptionsEngine({ container });
  cap.setSafeRect({ left: 48, top: 96, right: 1280, bottom: 980, osd_visible: true, hidden: true });
  assert.equal(container.style.visibility, "hidden");
  cap.setSafeRect({ left: 0, top: 96, right: 1920, bottom: 980, osd_visible: false, hidden: false });
  assert.equal(container.style.visibility, "");
  assert.equal(container.style.left, "0px");
  assert.equal(container.style.right, "0px");
  assert.equal(container.style.bottom, "100px");

  // 3. load_playback_season resolves from cmd.media_id (no cmd.tmdb_id needed)
  assert.deepEqual(
    resolvePlaybackSeasonTarget({ cmd: "load_playback_season", media_id: "series:77001", season: 2 }, {}, {}),
    { kind: "tmdb", tmdbId: 77001, season: 2, mediaId: "series:77001" },
  );
  assert.deepEqual(
    resolvePlaybackSeasonTarget(
      { cmd: "load_playback_season", media_id: "al:154587", season: 2 },
      {},
      { "al:154587": { 2: { work_id: 43, name: "Season 2" } } },
    ),
    { kind: "work", workId: 43, season: 2, mediaId: "al:154587", partName: "Season 2" },
  );

  // 5. brain_source sends "explicit" (never "manual") and Zig recognizes it as manual ("Set by hand")
  const appSource = fs.readFileSync(path.join(shellDir, "js/app.js"), "utf8");
  assert.ok(appSource.includes('brain_source: state.brainSourceManual ? "explicit" : "discovered"'));
  assert.equal(appSource.includes('brain_source: state.brainSourceManual ? "manual"'), false);
  assert.equal(host.feed(ABI.FeedKind.settings, JSON.stringify({ brain_source: "explicit" }), 0), 0);
});

// ---------------- D4-01: WebCrypto P-256 identity verification, pinning & same-origin Authorization guard ----------------

test("D4-01: verifyIdentityProof verifies Brain P-256 DER signatures and rejects tampering", async () => {
  const kp = generateBrainKeypair();
  const nonce = crypto.randomBytes(32);
  const proof = kp.signChallenge(nonce.toString("hex"), true);

  const verified = await verifyIdentityProof(new Uint8Array(nonce), proof);
  assert.equal(verified.fingerprint, kp.fingerprint);
  assert.equal(verified.requireAuth, true);

  // Tampered require_auth must fail
  await assert.rejects(
    verifyIdentityProof(new Uint8Array(nonce), { ...proof, require_auth: false }),
    /Invalid Brain identity signature/,
  );

  // Wrong nonce must fail
  const wrongNonce = new Uint8Array(32);
  wrongNonce[0] = nonce[0] ^ 0xff;
  await assert.rejects(
    verifyIdentityProof(wrongNonce, proof),
    /Invalid Brain identity signature/,
  );

  // Wrong public key must fail
  const other = generateBrainKeypair();
  await assert.rejects(
    verifyIdentityProof(new Uint8Array(nonce), { ...proof, public_key: other.pubHex }),
    /Invalid Brain identity signature/,
  );

  // DER edge cases
  assert.throws(() => derEcdsaToP1363(new Uint8Array([0x31, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x01])));
  assert.equal(bytesToHex(hexToBytes("04abcd")), "04abcd");
});

test("D4-01: BrainClient.connect pins P-256 identity, rejects key mismatch, and guards Authorization to same-origin", async () => {
  const kpA = generateBrainKeypair();
  const kpB = generateBrainKeypair();
  let activeKey = kpA;
  let requireAuth = false;
  const seenRequests = [];

  await withMockEnv(async (url, opts) => {
    const headers = (opts && opts.headers) || {};
    seenRequests.push({ url, headers, method: (opts && opts.method) || "GET" });
    if (url === "http://192.168.1.50:7420/health") {
      return { ok: true, status: 200, json: async () => ({ status: "ok", brain_id: "brain-alpha", brain_name: "Studio" }) };
    }
    if (url === "http://192.168.1.50:7420/api/v1/identity/challenge") {
      const body = JSON.parse(opts.body);
      assert.equal(headers.Authorization, undefined, "identity challenge must be unauthenticated");
      return { ok: true, status: 200, json: async () => activeKey.signChallenge(body.nonce, requireAuth) };
    }
    return { ok: true, status: 200, text: async () => JSON.stringify({ ok: true }) };
  }, async () => {
    const client = new BrainClient();
    const res = await client.connect("http://192.168.1.50:7420", { device_id: "webos-1" });
    assert.equal(res.needsPairing, false);
    assert.equal(res.fingerprint, kpA.fingerprint);
    assert.equal(client.getPinnedFingerprint("brain-alpha"), kpA.fingerprint);

    // Save a bearer token bound to verifiedBrainId + verifiedFingerprint
    client.saveBearer("brain-alpha", "secret-tv-token", kpA.fingerprint);

    // Same-origin relative path & same-origin absolute URL attach Authorization
    await client.requestRaw("/api/v1/home");
    assert.equal(seenRequests.at(-1).headers.Authorization, "Bearer secret-tv-token");
    await client.requestRaw("http://192.168.1.50:7420/api/v1/home");
    assert.equal(seenRequests.at(-1).headers.Authorization, "Bearer secret-tv-token");

    // Cross-origin absolute URL MUST NOT receive Authorization (even if caller passed one)
    await client.requestRaw("http://evil.example:7420/steal", {
      headers: { Authorization: "Bearer leaked", "X-Test": "1" },
    });
    assert.equal(seenRequests.at(-1).headers.Authorization, undefined);
    assert.equal(seenRequests.at(-1).headers["X-Test"], "1");

    // Different port on same host is also cross-origin -> MUST NOT receive Authorization
    await client.requestRaw("http://192.168.1.50:8080/other");
    assert.equal(seenRequests.at(-1).headers.Authorization, undefined);

    // Reconnect with SAME Brain key succeeds
    const client2 = new BrainClient();
    const res2 = await client2.connect("http://192.168.1.50:7420", { device_id: "webos-1" });
    assert.equal(res2.fingerprint, kpA.fingerprint);

    // MITM / different Brain key claiming the same brain_id MUST be rejected before any bearer leaves
    activeKey = kpB;
    const reqCountBefore = seenRequests.length;
    const client3 = new BrainClient();
    await assert.rejects(
      client3.connect("http://192.168.1.50:7420", { device_id: "webos-1" }),
      (err) => err && err.code === "IDENTITY_MISMATCH",
    );
    const afterReqs = seenRequests.slice(reqCountBefore);
    assert.equal(afterReqs.some((r) => r.headers.Authorization), false, "no bearer may leave on identity mismatch");
    assert.equal(client3.connected, false);
    assert.equal(client3.verifiedFingerprint, "");
  });
});

test("Review fixes: nested sync_timing, no 404 sync probe without sync_id, search rail entities, translate_foreign, and connect URL-switch race", async () => {
  // 1. player.js emits nested sync_timing:{available,original} and only polls getSubtitleSync with a manifest sync_id
  const bytes = readWasm("velvet_core.wasm");
  const host = new CoreHost(ABI, { nowUnix: () => 1764806400, utcOffsetSecs: () => 0 });
  await host.loadFromBytes(bytes, 0);

  const trackPayloads = [];
  const syncCalls = [];
  let manifestResp = {
    subtitles: [{ id: 0, label: "English", lang: "en", origin: "embedded", vtt_url: "/subs/0.vtt" }],
    auto_subtitle: 0,
  };
  const fakeVideo = {
    currentTime: 0,
    duration: 1800,
    paused: false,
    style: {},
    src: "",
    addEventListener() {},
    removeEventListener() {},
    load() {},
    play() { return Promise.resolve(); },
    pause() {},
    removeAttribute() {},
  };
  const loads = [];
  const captions = new CaptionsEngine({
    fetcher: (url) => {
      loads.push(url);
      return Promise.resolve("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHi\n");
    },
  });
  const restoreStorage = installMockStorage();
  const prevVelvetBrain = globalThis.VelvetBrain;
  globalThis.VelvetBrain = { isSafeHttpUrl: () => true };
  try {
    const player = new StarfishPlayer({
      video: fakeVideo,
      captions,
      core: {
        abi: ABI,
        setPlaybackMeta() {},
        setPlaybackClock() {},
        feed(kind, json) {
          if (kind === ABI.FeedKind.playback_tracks) {
            trackPayloads.push(JSON.parse(json));
            assert.equal(host.feed(kind, json, 0), 0, "Zig parsePlaybackTracks must accept nested sync_timing");
          }
        },
      },
      brain: {
        getDirectTracks: () => Promise.resolve(manifestResp),
        getSubtitleSync: (id) => {
          syncCalls.push(id);
          return Promise.resolve({ state: "timed", variant: id, offset_ms: 420 });
        },
        postProgress: () => Promise.resolve({}),
        releaseStream: () => Promise.resolve(),
      },
    });
    await player.start({ url: "http://192.168.1.50:7420/stream.mkv", playbackId: "pb-no-sync", mediaId: "movie:1" });
    await new Promise((r) => setTimeout(r, 15));
    assert.deepEqual(syncCalls, [], "must not poll /api/v1/subtitles/sync with playbackId when manifest has no sync_id");
    assert.ok(trackPayloads.length >= 1);
    assert.deepEqual(trackPayloads.at(-1).sync_timing, { available: false, original: false });
    assert.equal("sync_timing_available" in trackPayloads.at(-1), false);
    assert.equal("sync_timing_original" in trackPayloads.at(-1), false);

    // Now with a track carrying sync_id -> polls getSubtitleSync(sync_id) and flips sync_timing.available = true
    manifestResp = {
      subtitles: [{ id: 1, label: "English (Online)", lang: "en", origin: "external", sync_id: "sync-cap-9", vtt_url: "/subs/1.vtt" }],
      auto_subtitle: 1,
    };
    await player.start({ url: "http://192.168.1.50:7420/stream2.mkv", playbackId: "pb-with-sync", mediaId: "movie:2" });
    await new Promise((r) => setTimeout(r, 15));
    assert.deepEqual(syncCalls, ["sync-cap-9"]);
    assert.deepEqual(trackPayloads.at(-1).sync_timing, { available: true, original: false });
    assert.equal(loads.at(-1), "/subs/1.vtt?v=sync-cap-9");
    await captions.setOriginalTiming(true, 1);
    assert.equal(loads.at(-1), "/subs/1.vtt?original=1");
    let complete;
    captions.fetcher = () => new Promise((resolve) => { complete = resolve; });
    const swap = captions.setOriginalTiming(false, 1);
    assert.equal(captions.cues.length, 1, "retain original cues until the variant arrives");
    player.stop(true);
    complete("WEBVTT\n\n00:00:02.000 --> 00:00:03.000\nStale\n");
    assert.equal(await swap, false);
    assert.equal(captions.cues.length, 0);
  } finally {
    restoreStorage();
    globalThis.VelvetBrain = prevVelvetBrain;
  }

  // 2. app.js uses translate_foreign (not sub_translate_foreign) and Zig accepts it
  const appSource = fs.readFileSync(path.join(shellDir, "js/app.js"), "utf8");
  assert.ok(appSource.includes("patch.translate_foreign = cmd.translate_foreign"));
  // The profile GET / POST and socket path are exercised in profiles-radar.test.mjs.
  assert.equal(appSource.includes("patch.sub_translate_foreign"), false);
  assert.equal(appSource.includes("pp.sub_translate_foreign"), false);
  assert.equal(host.feed(ABI.FeedKind.settings, JSON.stringify({ translate_foreign: true }), 0), 0);

  // 3. composeSearchHomeSnapshot emits rail id="search" + rail.entities, strips old search rails, and Zig populates search hops
  const composedRaw = composeSearchHomeSnapshot(
    JSON.stringify({
      brain_name: "Home Brain",
      rails: [
        { id: "continue", section: "home", title: "Continue", card_style: "landscape", items: [] },
        { id: "search", section: "search", title: "Old", card_style: "poster", items: [] },
        { id: "search_results", section: "search", title: "Older", card_style: "poster", items: [] },
      ],
    }),
    JSON.stringify({ results: [{ id: "movie:438631", kind: "movie", title: "Dune" }] }),
    JSON.stringify({ connections: [{ kind: "person", id: "137427", name: "Denis Villeneuve", role: "Director" }] }),
  );
  const composed = JSON.parse(composedRaw);
  assert.equal(composed.rails.length, 2);
  assert.equal(composed.rails[1].id, "search");
  assert.equal(composed.rails[1].entities.length, 1);
  assert.equal("search_hops" in composed, false);
  assert.equal(host.feed(ABI.FeedKind.home, composedRaw, 0), 0);

  // 4. BrainClient.connect() URL-switch race: stale connect must never overwrite newer baseUrl or bind old identity
  const kpA = generateBrainKeypair();
  const kpB = generateBrainKeypair();
  let releaseBrainAHealth;
  await withMockEnv(async (url, opts) => {
    if (url === "http://brain-a.local:7420/health") {
      await new Promise((r) => { releaseBrainAHealth = r; });
      return { ok: true, status: 200, json: async () => ({ status: "ok", brain_id: "brain-a", brain_name: "Brain A" }) };
    }
    if (url === "http://brain-a.local:7420/api/v1/identity/challenge") {
      const body = JSON.parse(opts.body);
      return { ok: true, status: 200, json: async () => kpA.signChallenge(body.nonce, false) };
    }
    if (url === "http://brain-b.local:7420/health") {
      return { ok: true, status: 200, json: async () => ({ status: "ok", brain_id: "brain-b", brain_name: "Brain B" }) };
    }
    if (url === "http://brain-b.local:7420/api/v1/identity/challenge") {
      const body = JSON.parse(opts.body);
      return { ok: true, status: 200, json: async () => kpB.signChallenge(body.nonce, false) };
    }
    return { ok: true, status: 200, text: async () => JSON.stringify({ ok: true }) };
  }, async () => {
    const client = new BrainClient();
    const pA = client.connect("http://brain-a.local:7420", { device_id: "webos-1" });
    await new Promise((r) => setTimeout(r, 5));
    // User switches to Brain B before Brain A responds
    const resB = await client.connect("http://brain-b.local:7420", { device_id: "webos-1" });
    assert.equal(resB.fingerprint, kpB.fingerprint);
    assert.equal(client.baseUrl, "http://brain-b.local:7420");
    assert.equal(client.verifiedBrainId, "brain-b");
    assert.equal(client.verifiedFingerprint, kpB.fingerprint);

    // Now Brain A's delayed /health resolves -> must abort as superseded and leave Brain B intact!
    releaseBrainAHealth();
    await assert.rejects(pA, (err) => err && err.code === "CONNECT_SUPERSEDED");
    assert.equal(client.baseUrl, "http://brain-b.local:7420");
    assert.equal(client.verifiedBrainId, "brain-b");
    assert.equal(client.verifiedFingerprint, kpB.fingerprint);
  });
});

// ---------------- Out-of-order stream resolve fencing (issue #10) ----------------

test("webOS stream resolve fencing: out-of-order resolve never clobbers resolvedSources or plays wrong title", async () => {
  const resolveState = {
    resolveSeq: 1,
    activeResolveGen: 0,
    activeRequestId: null,
    resolvedSources: null,
  };

  const cmdA = { cmd: "fetch_streams", media_id: "movie:101", request_id: 1 };
  const cmdB = { cmd: "fetch_streams", media_id: "movie:202", request_id: 2 };

  // Request A starts first, then user navigates and starts Request B before A returns.
  const tokenA = beginStreamResolve(resolveState, cmdA);
  const tokenB = beginStreamResolve(resolveState, cmdB);

  // Request B resolves first -> commits Title B into resolvedSources with resolve_id = 2.
  const committedB = commitStreamResolve(
    resolveState,
    tokenB,
    cmdB,
    { candidates: [{ id: "stream-b1", direct_url: "https://cdn.example/b1.mkv" }] },
    { title: "Title B", kind: "movie" },
  );
  assert.ok(committedB);
  assert.equal(committedB.parsed.request_id, 2);
  assert.equal(committedB.parsed.resolve_id, 2);
  assert.equal(resolveState.resolvedSources.mediaId, "movie:202");
  assert.equal(resolveState.resolvedSources.resolveId, 2);

  // Request A finishes late (out of order) -> MUST be fenced and MUST NOT overwrite Title B.
  const committedA = commitStreamResolve(
    resolveState,
    tokenA,
    cmdA,
    { candidates: [{ id: "stream-a1", direct_url: "https://cdn.example/a1.mkv" }] },
    { title: "Title A", kind: "movie" },
  );
  assert.equal(committedA, null);
  assert.equal(resolveState.resolvedSources.mediaId, "movie:202");
  assert.equal(resolveState.resolvedSources.title, "Title B");
  assert.equal(resolveState.resolvedSources.resolveId, 2);

  // Late failure of Request A must also be ignored and leave Title B intact.
  assert.equal(failStreamResolve(resolveState, tokenA, cmdA), null);
  assert.equal(resolveState.resolvedSources.mediaId, "movie:202");

  // Playback for Title B with matching resolve_id succeeds and selects Title B's candidate.
  const validPick = selectResolvedStream(resolveState, {
    cmd: "play_stream",
    stream_id: "stream-b1",
    resolve_id: 2,
  });
  assert.equal(validPick.ok, true);
  assert.equal(validPick.src.mediaId, "movie:202");
  assert.equal(validPick.candidate.id, "stream-b1");

  // Stale play_stream carrying an outdated resolve_id is rejected before launching playback.
  const stalePick = selectResolvedStream(resolveState, {
    cmd: "play_stream",
    stream_id: "stream-b1",
    resolve_id: 1,
  });
  assert.equal(stalePick.ok, false);
  assert.equal(stalePick.reason, "stale_resolve");

  // Matching resolve_id with an unknown stream_id is also rejected.
  const missingCand = selectResolvedStream(resolveState, {
    cmd: "play_stream",
    stream_id: "stream-a1",
    resolve_id: 2,
  });
  assert.equal(missingCand.ok, false);
  assert.equal(missingCand.reason, "missing_candidate");

  // Active request failure clears resolvedSources and produces the failure payload.
  const tokenC = beginStreamResolve(resolveState, { cmd: "fetch_streams", media_id: "movie:303", request_id: 3 });
  assert.equal(resolveState.resolvedSources, null);
  const failureC = failStreamResolve(resolveState, tokenC, { cmd: "fetch_streams", media_id: "movie:303", request_id: 3 });
  assert.deepEqual(failureC, { candidates: [], request_id: 3, failed: true });
  assert.equal(resolveState.resolvedSources, null);
});

test("PIN wire: digit_0..9 are DpadAction 12..21, select carries a PIN only when typed, and refusals expose counts", async () => {
  for (let d = 0; d <= 9; d++) assert.equal(ABI.DpadAction["digit_" + d], 12 + d);
  assert.equal(Object.keys(ABI.DpadAction).length, 22);

  assert.equal(parseRetryAfter("45"), 45);
  assert.equal(parseRetryAfter(" 120 "), 120);
  assert.equal(parseRetryAfter("Wed, 21 Oct 2026 07:28:30 GMT", Date.parse("Wed, 21 Oct 2026 07:28:00 GMT")), 30);
  assert.equal(parseRetryAfter("soon"), null);
  assert.equal(parseRetryAfter(""), null);
  assert.equal(parseRetryAfter(null), null);

  const calls = [];
  const replies = [
    { ok: true, status: 200, text: async () => "{}" },
    { ok: true, status: 200, text: async () => "{}" },
    {
      ok: false, status: 429, headers: { get: name => (name === "Retry-After" ? "45" : null) },
      text: async () => JSON.stringify({ code: "PIN_LOCKED", error: "Too many tries", attempts_left: 0, retry_after: 999 }),
    },
    {
      ok: false, status: 403, headers: { get: () => null },
      text: async () => JSON.stringify({ code: "PIN_INVALID", error: "Wrong PIN", attempts_left: 2, pin_length: 6 }),
    },
    {
      ok: false, status: 403, headers: { get: () => null },
      text: async () => JSON.stringify({ code: "PIN_REQUIRED", pin_length: 12, attempts_left: -1, retry_after: 30 }),
    },
  ];
  await withMockEnv(async (url, opts) => {
    calls.push({ url, body: JSON.parse(opts.body) });
    return replies.shift();
  }, async () => {
    const client = new BrainClient();
    client.baseUrl = "http://192.168.1.50:7420";
    client.deviceProfile = { device_id: "webos-1" };
    const base = { profile_id: "profile:dad", expected_profile_id: "household", stop_playback: false };
    await client.selectProfile(base);
    await client.selectProfile({ ...base, stop_playback: true, pin: "123456" });
    assert.ok(calls.every(c => c.url.endsWith("/api/v1/profiles/select")));
    assert.deepEqual(calls[0].body, { device_id: "webos-1", ...base });
    assert.deepEqual(calls[1].body, { device_id: "webos-1", ...base, stop_playback: true, pin: "123456" });

    const locked = await client.selectProfile({ ...base, pin: "1x34" }).catch(e => e);
    assert.equal(calls[2].body.pin, undefined, "a malformed PIN is never sent");
    assert.equal(locked.status, 429);
    assert.equal(locked.code, "PIN_LOCKED");
    assert.equal(locked.retryAfter, 45, "the header wins over the body");
    assert.equal(locked.attemptsLeft, 0);

    const invalid = await client.selectProfile({ ...base, pin: "0000" }).catch(e => e);
    assert.equal(invalid.code, "PIN_INVALID");
    assert.equal(invalid.attemptsLeft, 2);
    assert.equal(invalid.pinLength, 6);
    assert.equal(invalid.retryAfter, undefined);
    assert.ok(!JSON.stringify(invalid).includes("0000") && !String(invalid.message).includes("0000"));

    const required = await client.selectProfile(base).catch(e => e);
    assert.equal(required.code, "PIN_REQUIRED");
    assert.equal(required.pinLength, undefined, "out-of-range lengths are dropped");
    assert.equal(required.attemptsLeft, undefined);
    assert.equal(required.retryAfter, 30);
  });
});

const vttWindow = (text, from = 0, until = 90, complete = 0) =>
  `WEBVTT\nNOTE velvet from=${from}.000 until=${until}.000 complete=${complete}\n\n00:00:01.000 --> 00:01:20.000\n${text}\n`;
const tick = () => new Promise((resolve) => setImmediate(resolve));

test("a pinned subtitle keeps its place and gets the new soundtrack's timing", async () => {
  const loads = [];
  const polls = [];
  const tracks = [];
  const captions = new CaptionsEngine({
    fetcher: (url) => { loads.push(url); return Promise.resolve(vttWindow(url)); },
  });
  const video = {
    currentTime: 5, duration: 1800, paused: false, style: {}, src: "",
    audioTracks: [{ enabled: true, language: "en" }, { enabled: false, language: "fr" }],
    addEventListener() {}, removeEventListener() {}, load() {}, pause() {}, removeAttribute() {},
    play() { return Promise.resolve(); },
  };
  const restoreStorage = installMockStorage();
  const prevVelvetBrain = globalThis.VelvetBrain;
  globalThis.VelvetBrain = { isSafeHttpUrl: () => true };
  const firstPoll = Promise.withResolvers();
  const player = new StarfishPlayer({
    video,
    captions,
    core: { abi: ABI, setPlaybackMeta() {}, setPlaybackClock() {}, feed() {} },
    brain: {
      getDirectTracks: (_, { audioIndex }) => {
        tracks.push(audioIndex);
        const audio = audioIndex ?? 0;
        const sub = (id) => ({ id, label: "English", lang: "en", origin: "embedded", sync_id: `sub${id}-audio${audio}`, vtt_url: `/subs/${id}.vtt` });
        return Promise.resolve({ subtitles: [sub(0), sub(1)], auto_subtitle: 0, audio_index: audio });
      },
      getSubtitleSync: (id) => {
        polls.push(id);
        return id === "sub1-audio0" ? firstPoll.promise : Promise.resolve({ state: "timed", variant: id });
      },
      postProgress: () => Promise.resolve({}),
      releaseStream: () => Promise.resolve(),
    },
  });
  try {
    await player.start({ url: "http://192.168.1.50:7420/a.mkv", playbackId: "pinned", mediaId: "movie:1" });
    await tick();
    player.selectSubtitle(1);
    await tick();
    assert.equal(polls.at(-1), "sub1-audio0");

    player.selectAudio(1);
    await tick();
    assert.equal(tracks.at(-1), 1, "the inventory is asked for the new soundtrack");
    assert.equal(captions.activeTrackId, 1, "the viewer's subtitle stays");
    assert.equal(polls.at(-1), "sub1-audio1");
    assert.equal(captions.variant, "sub1-audio1");
    assert.equal(player.syncAvailable, true);

    // The old soundtrack's answer comes too late to matter.
    firstPoll.resolve({ state: "timed", variant: "sub1-audio0" });
    await tick();
    assert.equal(captions.variant, "sub1-audio1");
    assert.equal(loads.some((url) => url.includes("v=sub1-audio0")), false);
  } finally {
    player.stop(true);
    restoreStorage();
    globalThis.VelvetBrain = prevVelvetBrain;
  }
});

test("Original timing outlives a new lease and a trip through Off", async () => {
  const loads = [];
  const captions = new CaptionsEngine({
    fetcher: (url) => { loads.push(url); return Promise.resolve(vttWindow(url)); },
  });
  const manifest = (sync) => ({ auto_subtitle: 0, subtitles: [0, 1].map((id) => ({ id, sync_id: sync, vtt_url: `/${id}.vtt` })) });
  captions.applyManifest(manifest("one"), 0);
  await tick();
  assert.equal(await captions.swapTiming("one", captions.prefersOriginal(), 0), true);
  assert.equal(loads.at(-1), "/0.vtt?v=one");
  await captions.setOriginalTiming(true, 0);
  assert.equal(loads.at(-1), "/0.vtt?original=1");

  captions.applyManifest(manifest("two"), 0);
  assert.equal(captions.useOriginalTiming, true);
  assert.equal(captions.prefersOriginal(), true);
  await captions.swapTiming("two", captions.prefersOriginal(), 0);
  assert.equal(loads.at(-1), "/0.vtt?original=1");
  assert.equal(captions.variant, "two");
  // It belongs to that subtitle alone.
  await captions.selectTrack(1, 0, true);
  assert.equal(captions.useOriginalTiming, false);
  await captions.selectTrack(null, 0, true);
  await captions.selectTrack(0, 0, true);
  assert.equal(captions.useOriginalTiming, true);
  await captions.swapTiming("two", captions.prefersOriginal(), 0);
  await captions.setOriginalTiming(false, 0);
  assert.equal(loads.at(-1), "/0.vtt?v=two");
  assert.equal(captions.useOriginalTiming, false);
});

test("a timing change survives a seek and a failed window", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const asked = [];
  const captions = new CaptionsEngine({
    fetcher: (url, from, signal) => {
      const request = Promise.withResolvers();
      asked.push({ url, from, signal, ...request });
      signal.addEventListener("abort", () => request.reject(new Error("aborted")));
      return request.promise;
    },
  });
  captions.applyManifest({ auto_subtitle: 0, subtitles: [{ id: 0, sync_id: "one", vtt_url: "/0.vtt" }] }, 0);
  await tick();
  asked[0].resolve(vttWindow("published"));
  await tick();

  let landed = null;
  captions.swapTiming("one", false, 0).then((ok) => { landed = ok; });
  // A seek mid-flight asks again at the new position, even inside the window already held.
  captions.poke(40, true);
  await tick();
  assert.equal(asked[1].signal.aborted, true);
  assert.deepEqual([asked[2].url, asked[2].from], ["/0.vtt?v=one", 40]);
  asked[2].reject(new Error("HTTP 502"));
  await tick();
  assert.equal(landed, null);
  assert.equal(captions.cues[0].text, "published", "the old cues stay up meanwhile");
  assert.equal(asked.length, 3, "and the Brain gets a moment");
  captions.renderAt(42);
  t.mock.timers.tick(1000);
  assert.equal(asked[3].from, 42);
  asked[3].resolve(vttWindow("corrected", 0, 90));
  await tick();
  assert.equal(landed, true);
  assert.equal(captions.cues.length, 1);
  assert.equal(captions.cues[0].text, "corrected");

  // A window that ends the film is not the whole film.
  captions.poke(1000, true);
  await tick();
  asked[4].resolve(vttWindow("the end", 1000, 1050, 1));
  await tick();
  captions.poke(1049, false);
  await tick();
  assert.equal(asked.length, 5, "nothing follows it");
  captions.poke(400, true);
  await tick();
  assert.equal(asked.length, 6, "but plenty comes before");
  captions.resetForPlayback();
});

test("a replacement that covers nothing at the playhead leaves the line on screen", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const note = (from, until, complete) => `WEBVTT\nNOTE velvet from=${from}.000 until=${until}.000 complete=${complete}\n`;
  const answers = [note(0, 0, 0), vttWindow("elsewhere", 600, 690), "WEBVTT\n", note(5, 5, 1)];
  const loads = [];
  const captions = new CaptionsEngine({
    fetcher: (url) => {
      loads.push(url);
      return Promise.resolve(url.includes("v=") ? answers.shift() : vttWindow("published"));
    },
  });
  captions.applyManifest({ auto_subtitle: 0, subtitles: [{ id: 0, sync_id: "one", vtt_url: "/0.vtt" }] }, 5);
  await tick();
  let landed = null;
  captions.swapTiming("one", false, 5).then((ok) => { landed = ok; });
  for (const wait of [1000, 2000, 4000]) {
    await tick();
    assert.deepEqual(captions.renderAt(5).bottom, ["published"]);
    assert.deepEqual([landed, captions.variant], [null, null]);
    t.mock.timers.tick(wait);
  }
  await tick();
  // Nothing more is said from here to the end, and that is an answer.
  assert.deepEqual([landed, captions.variant], [true, "one"]);
  assert.deepEqual(captions.renderAt(5).bottom, []);
  assert.equal(loads.length, 5);
  captions.resetForPlayback();
});

test("a replacement that ends just before the playhead leaves the line on screen", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const empty = (from, until, complete) => `WEBVTT\nNOTE velvet from=${from}.000 until=${until}.000 complete=${complete}\n`;
  const line = "WEBVTT\nNOTE velvet from=0.000 until=180.000 complete=0\n\n00:01:59.000 --> 00:02:02.000\npublished\n";
  // [the answer, the playhead, whether it covers it]. A window is half-open, and a complete one never ends.
  const cases = [
    [empty(0, 120, 0), 120.05, false],
    [empty(0, 120, 0), 120, false],
    [empty(121, 240, 0), 120.95, false],
    [empty(0, 120, 0), 119.95, true],
    [empty(120, 240, 0), 120, true],
    [empty(0, 120, 1), 120.05, true],
  ];
  for (const [answer, now, covers] of cases) {
    const why = `${answer.split("\n")[1]} at ${now}`;
    const answers = [answer, empty(120, 240, 0)];
    const captions = new CaptionsEngine({
      fetcher: (url) => Promise.resolve(url.includes("v=") ? answers.shift() : line),
    });
    captions.applyManifest({ auto_subtitle: 0, subtitles: [{ id: 0, sync_id: "one", vtt_url: "/0.vtt" }] }, now);
    await tick();
    let landed = null;
    captions.swapTiming("one", false, now).then((ok) => { landed = ok; });
    await tick();
    assert.equal(landed, covers ? true : null, why);
    assert.deepEqual(captions.renderAt(now).bottom, covers ? [] : ["published"], why);
    if (!covers) {
      captions.renderAt(121);
      t.mock.timers.tick(1000);
      await tick();
      assert.deepEqual([landed, captions.variant], [true, "one"], `${why}: asked again`);
    }
    captions.resetForPlayback();
  }
});

test("captions dropped to save memory are loaded again when the viewer goes back", async () => {
  const clock = (secs) => new Date(secs * 1000).toISOString().slice(11, 23);
  const line = (n) => `${clock(n / 2)} --> ${clock(n / 2 + 0.4)}\nLine ${n}\n`;
  const lines = (from, until) => Array.from({ length: (until - from) * 2 }, (_, i) => line(from * 2 + i)).join("\n");
  const END = 1500;
  for (const whole of [false, true]) {
    const asked = [];
    const captions = new CaptionsEngine({
      fetcher: (_, from) => {
        asked.push(from);
        if (whole) return Promise.resolve(`WEBVTT\n\n${lines(0, END)}`);
        const start = Math.floor(from / 60) * 60; // the Brain's own grid
        const until = Math.min(END, start + 120);
        return Promise.resolve(`WEBVTT\nNOTE velvet from=${start}.000 until=${until}.000 complete=${Number(until === END)}\n\n${lines(start, until)}`);
      },
    });
    captions.applyManifest({ auto_subtitle: 0, subtitles: [{ id: 0, vtt_url: "/0.vtt" }] }, 0);
    await tick();
    const shows = (at, why) => assert.deepEqual(captions.renderAt(at + 0.1).bottom, [`Line ${at * 2}`], `${why} at ${at}`);
    // 3,000 cues go by, and none is missed.
    for (let at = 0; at < END; at += 5) {
      captions.poke(at, false);
      await tick();
      shows(at, "playing");
    }
    assert.ok(captions.cues.length <= 1500);
    assert.equal(captions.complete, false);
    const before = asked.length;
    assert.ok(before < 40, `${before} requests`);
    captions.poke(END - 100, true);
    await tick();
    assert.equal(asked.length, before, "what is still held is not asked for again");
    captions.poke(10, true);
    await tick();
    assert.equal(asked.length, before + 1);
    shows(10, "back");
  }
});
