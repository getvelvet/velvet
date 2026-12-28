#!/usr/bin/env node
// Velvet for LG webOS: headless Chromium D-pad scroll-burst harness.
//
// Serves the packaged shell (`client-tv/web-shell/` + `client-tv/webos/`) next to a mocked Velvet Brain (HTTP + WS)
// and a generated JPEG/SVG artwork pool on unique URLs, then drives a 72-key lawnmower sweep
// across a 120-poster Trending wall under CDP CPU throttling and reports frame pacing, long
// tasks, and forced synchronous layouts.
//
//   node client-tv/webos/tests/scroll-burst.mjs            # full matrix (4x + 1x, 16/32/50 ms)
//   node client-tv/webos/tests/scroll-burst.mjs --quick    # primary config only (4x, 32 ms)
//   node client-tv/webos/tests/scroll-burst.mjs --no-tour  # skip the cross-screen smoke tour
//
// Environment:
//   PLAYWRIGHT_PATH       directory of the `playwright` package (else resolved from PATH)
//   CHROMIUM_PATH         Chromium/Chrome binary (default: first of the usual /usr/bin names)
//   SCROLL_BURST_REPEATS  runs per configuration; the median is reported (default 3)
//                         (`host_spin_ms` in each RUN line flags runs on a contended host)
//   SCROLL_BURST_STRICT   "1" also fails the run when a primary budget is missed
//   SCROLL_BURST_WARM_RAIL "1" also ships the 120 titles as a warm Trending rail inside
//                         /api/v1/home (the only way a shell that mishandles page 1 of
//                         `load_feed` can mount the wall; used for like-for-like baselines)
//   SCROLL_BURST_TUNE     "key=value,..." overrides of the shell's `TUNE` literals in the
//                         served copy of js/app.js (parameter sweeps; the file is untouched)
//   SCROLL_BURST_ART_DELAY_MS  artificial latency per artwork response (default 0)
//   SCROLL_BURST_SCREENSHOT  path prefix for a PNG of the stage after each run's dwell
//   SCROLL_BURST_MATRIX   "<cpu>x<cadence_ms>,..." replaces the matrix, e.g. "4x32,4x110"
//                         (110 ms is roughly a held remote's key-repeat interval)
//
// Exit code is non-zero when any functional assertion fails (keys lost, cards torn down,
// focus lamp off the card, backdrop/hero not showing the focused title after the dwell).

import http from "node:http";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
// Same overlay as scripts/stage-web-tv.py: the shared shell plus the LG files.
const appRoots = [path.resolve(__dirname, "../../web-shell"), path.resolve(__dirname, "..")];

const ITEM_COUNT = 120;
const COLS = 6;
const SWEEP_KEYS = 72;
const SEARCH_RESULTS = 8;
const DWELL_MS = 700;
const SCROLL_TAIL_MS = 300;
const FRAME_BUDGET_MS = 16.7;
const QUICK = process.argv.includes("--quick");
const TOUR = !process.argv.includes("--no-tour");
const REPEATS = Math.max(1, parseInt(process.env.SCROLL_BURST_REPEATS || "3", 10) || 3);
const STRICT = process.env.SCROLL_BURST_STRICT === "1";
const WARM_RAIL = process.env.SCROLL_BURST_WARM_RAIL === "1";
const ART_DELAY_MS = Math.max(0, parseInt(process.env.SCROLL_BURST_ART_DELAY_MS || "0", 10) || 0);
const TUNE_OVERRIDES = String(process.env.SCROLL_BURST_TUNE || "")
  .split(",")
  .map((kv) => kv.trim())
  .filter(Boolean)
  .map((kv) => {
    const eq = kv.indexOf("=");
    const key = kv.slice(0, eq).trim();
    const value = Number(kv.slice(eq + 1));
    if (eq <= 0 || !/^[A-Za-z]+$/.test(key) || !isFinite(value)) throw new Error("bad SCROLL_BURST_TUNE entry: " + kv);
    return { key, value };
  });

// Rewrites `key: <number>` inside the shell's TUNE table for the served copy only.
function applyTune(source) {
  let out = source;
  for (const { key, value } of TUNE_OVERRIDES) {
    const re = new RegExp("(\\b" + key + ":\\s*)-?[0-9.]+");
    if (!re.test(out)) throw new Error("SCROLL_BURST_TUNE: `" + key + "` is not a TUNE literal in js/app.js");
    out = out.replace(re, "$1" + value);
  }
  return out;
}

// SCROLL_BURST_MATRIX="4x32,4x110" replaces the default matrix (first entry is primary).
const MATRIX = String(process.env.SCROLL_BURST_MATRIX || "")
  .split(",")
  .map((m) => m.trim())
  .filter(Boolean)
  .map((m, i) => {
    const parts = /^(\d+)x(\d+)$/.exec(m);
    if (!parts) throw new Error("bad SCROLL_BURST_MATRIX entry: " + m);
    return { rate: parseInt(parts[1], 10), cadence: parseInt(parts[2], 10), primary: i === 0 };
  });

const CONFIGS = MATRIX.length
  ? MATRIX
  : QUICK
  ? [{ rate: 4, cadence: 32, primary: true }]
  : [
      { rate: 4, cadence: 32, primary: true },
      { rate: 4, cadence: 16 },
      { rate: 4, cadence: 50 },
      { rate: 1, cadence: 32 },
      { rate: 1, cadence: 16 },
      { rate: 1, cadence: 50 },
    ];

// ---------------- Tooling resolution ----------------
function loadPlaywright() {
  const candidates = [];
  if (process.env.PLAYWRIGHT_PATH) candidates.push(process.env.PLAYWRIGHT_PATH);
  candidates.push("playwright");
  try {
    const bin = fs.realpathSync(execFileSync("which", ["playwright"], { encoding: "utf8" }).trim());
    let dir = path.dirname(bin);
    for (let i = 0; i < 6; i++) {
      candidates.push(path.join(dir, "node_modules", "playwright"));
      if (path.basename(dir) === "playwright") candidates.push(dir);
      dir = path.dirname(dir);
    }
  } catch (_) {}
  candidates.push(path.join(os.homedir(), ".local/share/mise/installs/playwright/latest/node_modules/playwright"));
  for (const c of candidates) {
    try {
      return require(c);
    } catch (_) {}
  }
  throw new Error("Playwright not found. Set PLAYWRIGHT_PATH to the `playwright` package directory.");
}

function findChromium() {
  const candidates = [
    process.env.CHROMIUM_PATH,
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
  ].filter(Boolean);
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error("Chromium not found. Set CHROMIUM_PATH.");
}

// ---------------- Mock catalog (mirrors client-tv/engine/src/webos_bench.zig) ----------------
const TITLES = [
  "The Long Night of Saint Ambrose", "Ochre", "A Quiet Arrangement in Blue", "Northbound",
  "The Cartographer's Daughter", "Rust & Ivory", "Half Past the Hour of the Wolf", "Teal",
  "Lanterns Over the Estuary", "What the River Kept", "Basalt", "The Second Projectionist",
];
const DIRECTORS = ["Ines Varga", "Tomas Okonkwo-Reyes", "Hye-jin Sol", "Marguerite Delacroix-Ng", "Abel Thorne"];
const CERTS = ["PG", "PG-13", "R", "TV-MA", "NR"];
const GENRES = ["Drama", "Science Fiction", "Thriller", "Adventure", "Mystery", "Animation", "Romance"];
const OVERVIEWS = [
  "A night-shift archivist finds a reel that should not exist, and the town that filmed it would rather she never threaded it.",
  "Two estranged siblings inherit a failing cinema and one last season to decide what it owes the street it stands on.",
  "When the tide charts stop agreeing with the sea, a harbor pilot follows the error upriver to its quiet source.",
  "An aging stunt double is hired to teach a rising star how to fall, and learns what she never got to land.",
];

function makeItem(i, runTag) {
  const tmdb = 100000 + i * 37;
  const runtime = 84 + ((i * 13) % 97);
  const title = TITLES[i % TITLES.length] + " " + (i + 1);
  const year = 1984 + ((i * 7) % 42);
  const item = {
    id: "movie:" + tmdb,
    ids: { tmdb, imdb: "tt" + String(1000000 + i * 91).padStart(7, "0"), trakt: null },
    kind: "movie",
    title,
    year,
    premiered: year + "-0" + (1 + (i % 9)) + "-1" + (i % 10),
    overview: OVERVIEWS[i % OVERVIEWS.length] + " Chapter " + (i + 1) + " of a longer winter.",
    rating: 5 + (i % 4) + ((i * 3) % 10) / 10,
    mdblist_score: 55 + ((i * 11) % 40),
    runtime_mins: runtime,
    certification: CERTS[i % CERTS.length],
    director: DIRECTORS[i % DIRECTORS.length],
    genres: [GENRES[i % GENRES.length], GENRES[(i + 3) % GENRES.length]],
    poster_path: "/api/v1/artwork/poster/" + runTag + "-tmdb-" + tmdb + "-w500.jpg",
    landscape_path: null,
    backdrop_path: "/api/v1/artwork/backdrop/" + runTag + "-tmdb-" + tmdb + (i % 2 ? "-w1920.jpg" : "-w1280.jpg"),
    clearlogo_path: i % 5 === 4 ? null : "/api/v1/artwork/clearlogo/" + runTag + "-tmdb-" + tmdb + "-logo.svg",
    trailer_youtube_key: null,
    palette: {
      focus_rgb: [120 + ((i * 29) % 120), 60 + ((i * 17) % 150), 40 + ((i * 43) % 160)],
      ambient_rgb: [14 + (i % 22), 12 + ((i * 3) % 20), 10 + ((i * 5) % 18)],
      on_focus_rgb: [18, 16, 14],
    },
    progress: null,
  };
  if (i % 20 < 3) {
    const dur = runtime * 60;
    item.progress = {
      media_id: item.id, kind: "movie", title, season: null, episode: null,
      position_secs: Math.floor(dur * 0.15), duration_secs: dur, percent: 15.0, watched: false,
      last_played: "2026-11-28T17:45:00Z",
    };
  }
  return item;
}

function makeFeed(feedKey, runTag) {
  const items = [];
  for (let i = 0; i < ITEM_COUNT; i++) items.push(makeItem(i, runTag));
  return { feed: feedKey, title: "Trending Movies", section: "movies", page: 1, has_more: false, items };
}

function makeHome(runTag) {
  const warm = WARM_RAIL
    ? [{ id: "movies_trending_warm", section: "movies", title: "Trending Movies", card_style: "poster", items: makeFeed("x", runTag).items }]
    : [];
  return {
    generated_at: "2026-11-28T18:00:00Z",
    brain_name: "Bench Brain",
    rails: warm.concat([{
      id: "continue_watching",
      section: "movies",
      title: "Continue Watching",
      card_style: "landscape",
      items: [{
        id: "movie:693134",
        ids: { tmdb: 693134, imdb: "tt15239678", trakt: 725216 },
        kind: "movie",
        title: "Dune: Part Two",
        year: 2024,
        premiered: "2024-02-27",
        overview: "Follow the mythic journey of Paul Atreides as he unites with Chani and the Fremen while on a path of revenge against the conspirators who destroyed his family.",
        rating: 8.5,
        mdblist_score: 88,
        runtime_mins: 166,
        certification: "PG-13",
        director: "Denis Villeneuve",
        genres: ["Science Fiction", "Adventure"],
        poster_path: "/api/v1/artwork/poster/" + runTag + "-cw-w500.jpg",
        landscape_path: "/api/v1/artwork/backdrop/" + runTag + "-cw-land-w1280.jpg",
        backdrop_path: "/api/v1/artwork/backdrop/" + runTag + "-cw-w1920.jpg",
        clearlogo_path: "/api/v1/artwork/clearlogo/" + runTag + "-cw-logo.svg",
        trailer_youtube_key: null,
        palette: { focus_rgb: [233, 218, 187], ambient_rgb: [24, 19, 16], on_focus_rgb: [18, 16, 14] },
        progress: {
          media_id: "movie:693134", kind: "movie", title: "Dune: Part Two", season: null, episode: null,
          position_secs: 3600.0, duration_secs: 9960.0, percent: 36.25, watched: false,
          last_played: "2026-11-28T17:45:00Z",
        },
      }],
    }]),
  };
}

// ---------------- Artwork pool (real JPEG bytes, encoded once by Chromium) ----------------
const POOL_SPECS = [
  { key: "poster", w: 500, h: 750, n: 6 },
  { key: "backdrop1280", w: 1280, h: 720, n: 6 },
  { key: "backdrop1920", w: 1920, h: 1080, n: 6 },
];

// Search answers in the Home shape with a lead "search" rail (what the core keys on).
function makeSearch(query, runTag) {
  const home = makeHome(runTag);
  const items = [];
  for (let i = 0; i < SEARCH_RESULTS; i++) items.push(makeItem(200 + i, runTag + "-s" + query.length));
  home.rails.unshift({ id: "search", section: "search", title: "Search: " + query, card_style: "poster", items });
  return home;
}

async function generateArtworkPool(browser) {
  const ctx = await browser.newContext();
  const page = await ctx.newPage();
  await page.goto("about:blank");
  const encoded = await page.evaluate((specs) => {
    function rng(seed) {
      var a = seed >>> 0;
      return function () {
        a = (a + 0x6d2b79f5) >>> 0;
        var t = a;
        t = Math.imul(t ^ (t >>> 15), t | 1);
        t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
      };
    }
    var out = {};
    specs.forEach(function (spec, si) {
      out[spec.key] = [];
      for (var v = 0; v < spec.n; v++) {
        var rand = rng(1000 + si * 97 + v * 13);
        var c = document.createElement("canvas");
        c.width = spec.w;
        c.height = spec.h;
        var g = c.getContext("2d");
        var hue = Math.floor(rand() * 360);
        var grad = g.createLinearGradient(0, 0, spec.w, spec.h);
        grad.addColorStop(0, "hsl(" + hue + ",42%,22%)");
        grad.addColorStop(0.55, "hsl(" + ((hue + 40) % 360) + ",36%,34%)");
        grad.addColorStop(1, "hsl(" + ((hue + 300) % 360) + ",48%,12%)");
        g.fillStyle = grad;
        g.fillRect(0, 0, spec.w, spec.h);
        for (var s = 0; s < 90; s++) {
          g.globalAlpha = 0.08 + rand() * 0.22;
          g.fillStyle = "hsl(" + Math.floor(rand() * 360) + ",50%," + Math.floor(20 + rand() * 55) + "%)";
          g.beginPath();
          g.arc(rand() * spec.w, rand() * spec.h, 20 + rand() * spec.w * 0.22, 0, Math.PI * 2);
          g.fill();
        }
        g.globalAlpha = 1;
        // Film-grain noise so the JPEG carries photographic entropy (not a flat gradient).
        var img = g.getImageData(0, 0, spec.w, spec.h);
        var d = img.data;
        for (var p = 0; p < d.length; p += 4) {
          var n = (rand() - 0.5) * 22;
          d[p] += n;
          d[p + 1] += n;
          d[p + 2] += n;
        }
        g.putImageData(img, 0, 0);
        out[spec.key].push(c.toDataURL("image/jpeg", 0.82).split(",")[1]);
      }
    });
    return out;
  }, POOL_SPECS);
  await ctx.close();
  const pool = {};
  for (const spec of POOL_SPECS) pool[spec.key] = encoded[spec.key].map((b64) => Buffer.from(b64, "base64"));
  return pool;
}

function clearlogoSvg(name) {
  const m = /tmdb-(\d+)/.exec(name);
  const idx = m ? (parseInt(m[1], 10) - 100000) / 37 : 0;
  const title = (TITLES[((idx % TITLES.length) + TITLES.length) % TITLES.length] || "Velvet").replace(/&/g, "&amp;");
  return '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 900 300" width="900" height="300">' +
    '<text x="0" y="190" font-family="sans-serif" font-weight="800" font-size="78" fill="#F2EFEA" letter-spacing="-2">' +
    title + "</text></svg>";
}

function hashName(name) {
  let h = 2166136261;
  for (let i = 0; i < name.length; i++) h = Math.imul(h ^ name.charCodeAt(i), 16777619);
  return h >>> 0;
}

// ---------------- Mock Brain + static shell server ----------------
const MIME = {
  ".html": "text/html; charset=utf-8", ".css": "text/css; charset=utf-8", ".js": "application/javascript; charset=utf-8",
  ".json": "application/json", ".wasm": "application/wasm", ".svg": "image/svg+xml", ".png": "image/png",
  ".jpg": "image/jpeg", ".woff2": "font/woff2", ".woff": "font/woff", ".ttf": "font/ttf", ".wav": "audio/wav",
  ".ico": "image/x-icon",
};

function startServer(pool, shared) {
  const sockets = new Set();
  function json(res, code, body) {
    const txt = JSON.stringify(body);
    res.writeHead(code, { "Content-Type": "application/json", "Cache-Control": "no-store", "Content-Length": Buffer.byteLength(txt) });
    res.end(txt);
  }
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    const p = decodeURIComponent(url.pathname);
    req.resume();
    if (process.env.SCROLL_BURST_DEBUG === "1" && p.indexOf("/api/v1/artwork/") !== 0) console.log("[brain] " + req.method + " " + req.url);
    if (p === "/health") return json(res, 200, { status: "ok", brain_id: "bench-brain-0001", brain_name: "Bench Brain", version: "0.0.0-bench" });
    if (p === "/api/v1/devices/register") return json(res, 200, { ok: true });
    if (p === "/api/v1/home") return json(res, 200, makeHome(shared.runTag));
    if (p === "/api/v1/discovery") return json(res, 200, { categories: [] });
    if (p === "/api/v1/search") {
      const q = url.searchParams.get("q") || "";
      shared.searchQueries.push(q);
      return json(res, 200, makeSearch(q, shared.runTag));
    }
    if (p === "/api/v1/system/update") return json(res, 200, { current_version: "0.2.0", update_available: false, status: "ok", enabled: true, install_kind: "tarball" });
    if (p === "/api/v1/ws/ticket") return json(res, 200, { ticket: "bench-ticket" });
    if (p.indexOf("/api/v1/feed/") === 0) {
      shared.feedRequests += 1;
      return json(res, 200, makeFeed(p.slice("/api/v1/feed/".length), shared.runTag));
    }
    if (p.indexOf("/api/v1/artwork/") === 0) {
      const parts = p.slice("/api/v1/artwork/".length).split("/");
      const variant = parts[0];
      const name = parts.slice(1).join("/");
      shared.artRequests += 1;
      shared.artByKind[variant] = (shared.artByKind[variant] || 0) + 1;
      let body;
      let type = "image/jpeg";
      if (variant === "clearlogo") {
        body = Buffer.from(clearlogoSvg(name));
        type = "image/svg+xml";
      } else if (variant === "poster") {
        body = pool.poster[hashName(name) % pool.poster.length];
      } else {
        const set = /w1920/.test(name) ? pool.backdrop1920 : pool.backdrop1280;
        body = set[hashName(name) % set.length];
      }
      const send = () => {
        res.writeHead(200, { "Content-Type": type, "Cache-Control": "public, max-age=86400", "Content-Length": body.length });
        res.end(body);
      };
      if (ART_DELAY_MS > 0) setTimeout(send, ART_DELAY_MS);
      else send();
      return undefined;
    }
    if (p.indexOf("/api/") === 0) return json(res, 404, { error: "not_found" });

    const rel = p === "/" ? "index.html" : p.replace(/^\/+/, "");
    const candidates = appRoots.map((root) => path.resolve(root, rel));
    if (candidates.some((file, i) => file.indexOf(appRoots[i] + path.sep) !== 0)) {
      res.writeHead(403);
      return res.end();
    }
    const file = candidates.find((candidate) => fs.existsSync(candidate)) || candidates[0];
    fs.readFile(file, (err, raw) => {
      let data = raw;
      if (err) {
        res.writeHead(404);
        return res.end();
      }
      if (rel === "js/app.js" && TUNE_OVERRIDES.length) data = Buffer.from(applyTune(data.toString("utf8")));
      // Cross-origin isolation only raises the page's timer resolution (100 us -> 5 us), so
      // rAF deltas resolve a 16.667 ms vsync instead of rounding it to 16.6 / 16.7 / 16.8.
      res.writeHead(200, {
        "Content-Type": MIME[path.extname(file)] || "application/octet-stream",
        "Cache-Control": "no-store",
        "Content-Length": data.length,
        "Cross-Origin-Opener-Policy": "same-origin",
        "Cross-Origin-Embedder-Policy": "require-corp",
      });
      res.end(data);
    });
  });
  server.on("upgrade", (req, socket) => {
    if (!/^\/ws\/remote/.test(req.url || "")) return socket.destroy();
    const accept = crypto.createHash("sha1").update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
    socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n");
    sockets.add(socket);
    socket.on("data", () => {});
    socket.on("error", () => {});
    socket.on("close", () => sockets.delete(socket));
  });
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      resolve({
        origin: "http://127.0.0.1:" + server.address().port,
        close: () => new Promise((done) => {
          for (const s of sockets) s.destroy();
          server.close(() => done());
          if (server.closeAllConnections) server.closeAllConnections();
        }),
      });
    });
  });
}

// ---------------- Measurement helpers ----------------
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function sleepUntil(due) {
  for (;;) {
    const left = due - performance.now();
    if (left <= 0) return;
    if (left > 2.5) await sleep(left - 2);
    else await new Promise((r) => setImmediate(r));
  }
}

function percentile(sorted, q) {
  if (!sorted.length) return 0;
  return sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * q))];
}

// Fixed single-thread workload timed right before each run. Frame pacing under CPU
// throttling is only comparable between runs whose `host_spin_ms` is similar: a busy host
// (other builds, thermal throttling) shows up here before it shows up as dropped frames.
function hostSpinMs() {
  const t0 = performance.now();
  let x = 0;
  for (let i = 0; i < 3e7; i++) x = (x + i * i) % 1000003;
  return performance.now() - t0 + (x < 0 ? 1 : 0);
}

function median(values) {
  const s = values.slice().sort((a, b) => a - b);
  return s.length ? s[Math.floor((s.length - 1) / 2)] : 0;
}

function lawnmowerKeys(count) {
  const keys = [];
  let right = true;
  let col = 0;
  while (keys.length < count) {
    const atEnd = right ? col === COLS - 1 : col === 0;
    if (atEnd) {
      keys.push("ArrowDown");
      right = !right;
    } else {
      keys.push(right ? "ArrowRight" : "ArrowLeft");
      col += right ? 1 : -1;
    }
  }
  return keys;
}

function expectedIndex(keys) {
  let row = 0;
  let col = 0;
  for (const k of keys) {
    if (k === "ArrowRight") col += 1;
    else if (k === "ArrowLeft") col -= 1;
    else if (k === "ArrowDown") row += 1;
    else if (k === "ArrowUp") row -= 1;
  }
  return row * COLS + col;
}

const KEY_CODES = { ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Enter: 13, Escape: 27 };

function sendKey(cdp, key) {
  const base = { key, code: key, windowsVirtualKeyCode: KEY_CODES[key], nativeVirtualKeyCode: KEY_CODES[key] };
  return Promise.all([
    cdp.send("Input.dispatchKeyEvent", Object.assign({ type: "rawKeyDown" }, base)),
    cdp.send("Input.dispatchKeyEvent", Object.assign({ type: "keyUp" }, base)),
  ]);
}

// Layout / style-recalc trace slices that run *inside* script (event handler, timer, rAF or
// promise callback) are synchronous forced reflows; the same slices at task top level are the
// normal rendering-pipeline update.
const SCRIPT_SLICES = { EventDispatch: 1, FunctionCall: 1, TimerFire: 1, FireAnimationFrame: 1, RunMicrotasks: 1 };
const STYLE_SLICES = { UpdateLayoutTree: 1, RecalculateStyles: 1, RecalcStyle: 1 };

function analyzeTrace(events) {
  const byThread = new Map();
  for (const e of events) {
    if (!e || !e.name || e.ts === undefined) continue;
    const interesting = SCRIPT_SLICES[e.name] || STYLE_SLICES[e.name] || e.name === "Layout";
    if (!interesting) continue;
    const key = e.pid + ":" + e.tid;
    if (!byThread.has(key)) byThread.set(key, []);
    byThread.get(key).push(e);
  }
  let forcedLayouts = 0;
  let forcedStyles = 0;
  let layouts = 0;
  for (const list of byThread.values()) {
    list.sort((a, b) => a.ts - b.ts);
    const slices = [];
    const open = [];
    for (const e of list) {
      if (e.ph === "X") slices.push({ name: e.name, start: e.ts, end: e.ts + (e.dur || 0) });
      else if (e.ph === "B") open.push(e);
      else if (e.ph === "E") {
        for (let i = open.length - 1; i >= 0; i--) {
          if (open[i].name === e.name) {
            slices.push({ name: e.name, start: open[i].ts, end: e.ts });
            open.splice(i, 1);
            break;
          }
        }
      }
    }
    const script = slices.filter((s) => SCRIPT_SLICES[s.name]);
    for (const s of slices) {
      const isLayout = s.name === "Layout";
      const isStyle = !!STYLE_SLICES[s.name];
      if (!isLayout && !isStyle) continue;
      if (isLayout) layouts += 1;
      const inside = script.some((j) => j.start <= s.start && j.end >= s.end);
      if (!inside) continue;
      if (isLayout) forcedLayouts += 1;
      else forcedStyles += 1;
    }
  }
  return { forcedLayouts, forcedStyles, layouts };
}

function metricsMap(result) {
  const m = {};
  for (const e of result.metrics) m[e.name] = e.value;
  return m;
}

// ---------------- One measured run ----------------
// Boots the shell against the mock Brain and parks focus on card 0 of the Trending wall.
async function openShell(browser, origin) {
  const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, deviceScaleFactor: 1 });
  await context.addInitScript((brainOrigin) => {
    try {
      localStorage.setItem("velvet_brain_url_v2", brainOrigin);
    } catch (_) {}
  }, origin);
  const page = await context.newPage();
  const pageErrors = [];
  page.on("pageerror", (err) => pageErrors.push(String(err && err.message ? err.message : err)));
  if (process.env.SCROLL_BURST_DEBUG === "1") {
    page.on("console", (msg) => console.log("[page " + msg.type() + "] " + msg.text()));
    page.on("requestfailed", (req) => console.log("[page requestfailed] " + req.url()));
  }
  const cdp = await context.newCDPSession(page);
  const shell = { context, page, cdp, pageErrors };
  try {
    await page.goto(origin + "/index.html", { waitUntil: "domcontentloaded" });
    await page.evaluate(() => {
      if (window.VelvetNavSounds) {
        window.VelvetNavSounds.play = function () {};
        window.VelvetNavSounds.preload = function () {};
      }
    });
    await page.waitForFunction(() => {
      var ov = document.getElementById("setup-overlay");
      return ov && ov.hidden && document.getElementById("wall-grid").children.length >= 1;
    }, null, { timeout: 20000 });

    // Continue Watching -> top tabs -> Trending (answers `load_feed`) -> grid.
    if (await page.evaluate(() => !!document.querySelector("#wall-grid .focused"))) {
      await sendKey(cdp, "ArrowUp");
    }
    await sendKey(cdp, "ArrowRight");
    await page.waitForFunction((n) => document.getElementById("wall-grid").children.length === n, ITEM_COUNT, { timeout: 20000 });
    await sendKey(cdp, "ArrowDown");
    await page.waitForFunction(() => {
      var f = document.querySelector("#wall-grid .focused");
      return f && f.dataset.i === "0";
    }, null, { timeout: 10000 });
  } catch (err) {
    await reportShellState(shell);
    await context.close();
    throw err;
  }
  return shell;
}

async function reportShellState(shell) {
  const state = await shell.page.evaluate(() => ({
    overlayHidden: document.getElementById("setup-overlay").hidden,
    setupMessage: document.getElementById("setup-message").textContent,
    cards: document.getElementById("wall-grid").children.length,
    activeTab: (document.querySelector("#tab-bar .active") || {}).textContent || "",
    focused: (document.querySelector(".focused") || {}).className || "",
  })).catch(() => null);
  console.error("shell state at failure: " + JSON.stringify(state) + " page errors: " + JSON.stringify(shell.pageErrors));
}

async function runOnce(browser, origin, shared, cfg, rep) {
  shared.runTag = "c" + cfg.rate + "x" + cfg.cadence + "r" + rep + "t" + Date.now().toString(36);
  const shell = await openShell(browser, origin);
  const { context, page, cdp, pageErrors } = shell;

  try {
    // Let the first two rows of posters and the first backdrop land before measuring.
    await page.waitForFunction(() => {
      var imgs = document.querySelectorAll("#wall-grid img");
      var n = Math.min(imgs.length, 12);
      if (n === 0) return false;
      for (var i = 0; i < n; i++) {
        if (!imgs[i].complete || imgs[i].naturalWidth === 0) return false;
      }
      return true;
    }, null, { timeout: 20000 });
    await sleep(900);

    await page.evaluate(() => {
      var b = { keys: 0, firstKeyAt: 0, lastKeyAt: 0, raf: [], long: [], backdrops: [], running: true, firstCard: document.getElementById("wall-grid").children[0] };
      window.__scrollBurst = b;
      document.addEventListener("keydown", function () {
        b.keys += 1;
        b.lastKeyAt = performance.now();
        if (!b.firstKeyAt) b.firstKeyAt = b.lastKeyAt;
      }, true);
      var last = 0;
      function loop(ts) {
        if (last) b.raf.push([ts, ts - last]);
        last = ts;
        if (b.running) requestAnimationFrame(loop);
      }
      requestAnimationFrame(loop);
      // Backdrop timeline: which layer is the shown one after every src / class / style
      // write (attribute reads only, so observing never forces style or layout).
      var layers = document.querySelectorAll("#backdrop-layer img");
      function shownBackdrop() {
        var top = "";
        for (var i = 0; i < layers.length; i++) {
          var el = layers[i];
          if (el.classList.contains("live")) return el.getAttribute("src") || "";
          if (el.style.opacity === "1") top = el.getAttribute("src") || "";
        }
        return top;
      }
      var lastShown = shownBackdrop();
      var mo = new MutationObserver(function () {
        var now = shownBackdrop();
        if (now === lastShown) return;
        lastShown = now;
        b.backdrops.push([performance.now(), now]);
      });
      for (var li = 0; li < layers.length; li++) mo.observe(layers[li], { attributes: true, attributeFilter: ["src", "class", "style"] });
      try {
        new PerformanceObserver(function (list) {
          var es = list.getEntries();
          for (var i = 0; i < es.length; i++) b.long.push([es[i].startTime, es[i].duration]);
        }).observe({ entryTypes: ["longtask"] });
      } catch (_) {}
    });

    await cdp.send("Performance.enable");
    await cdp.send("Emulation.setCPUThrottlingRate", { rate: cfg.rate });
    const traceEvents = [];
    cdp.on("Tracing.dataCollected", (ev) => {
      for (const e of ev.value) traceEvents.push(e);
    });
    const traceDone = new Promise((resolve) => cdp.once("Tracing.tracingComplete", resolve));
    await cdp.send("Tracing.start", { transferMode: "ReportEvents", traceConfig: { includedCategories: ["devtools.timeline"] } });
    await sleep(120);
    const hostSpin = hostSpinMs();
    const before = metricsMap(await cdp.send("Performance.getMetrics"));
    shared.artByKind = {};

    const keys = lawnmowerKeys(SWEEP_KEYS);
    const sends = [];
    const t0 = performance.now() + 20;
    for (let i = 0; i < keys.length; i++) {
      await sleepUntil(t0 + i * cfg.cadence);
      sends.push(sendKey(cdp, keys[i]));
    }
    const lastSentAt = performance.now();
    await Promise.all(sends);
    await page.waitForFunction((n) => window.__scrollBurst.keys >= n, SWEEP_KEYS, { timeout: 30000, polling: 25 }).catch(() => {});
    const keyDrainMs = performance.now() - lastSentAt;
    await sleep(DWELL_MS);

    const after = metricsMap(await cdp.send("Performance.getMetrics"));
    const artByKind = shared.artByKind;
    await cdp.send("Tracing.end");
    await traceDone;
    await cdp.send("Emulation.setCPUThrottlingRate", { rate: 1 });

    const feed = makeFeed("x", shared.runTag);
    const wantIdx = expectedIndex(keys);
    const want = feed.items[wantIdx];
    const dom = await page.evaluate((args) => {
      var b = window.__scrollBurst;
      b.running = false;
      var grid = document.getElementById("wall-grid");
      var focused = grid.querySelector(".focused");
      var lamp = document.getElementById("wall-focus-lamp");
      var layers = document.querySelectorAll("#backdrop-layer img");
      var top = null;
      for (var i = 0; i < layers.length; i++) {
        var cs = getComputedStyle(layers[i]);
        if (parseFloat(cs.opacity) < 0.99) continue;
        var z = parseInt(cs.zIndex, 10) || 0;
        if (!top || z >= top.z) top = { z: z, src: layers[i].currentSrc || layers[i].src || "", nw: layers[i].naturalWidth, complete: layers[i].complete };
      }
      var logoWrap = document.getElementById("hero-logo-wrap");
      var logo = document.getElementById("hero-clearlogo");
      var title = document.getElementById("hero-title");
      var fr = focused ? focused.getBoundingClientRect() : null;
      var lr = lamp && !lamp.hidden ? lamp.getBoundingClientRect() : null;
      return {
        keys: b.keys,
        firstKeyAt: b.firstKeyAt,
        lastKeyAt: b.lastKeyAt,
        raf: b.raf,
        long: b.long,
        backdrops: b.backdrops,
        cards: grid.children.length,
        firstCardRetained: grid.children[0] === b.firstCard,
        focusedIdx: focused ? parseInt(focused.dataset.i, 10) : -1,
        focusedCount: grid.querySelectorAll(".focused").length,
        focusedImg: (function () {
          var im = focused ? focused.querySelector("img") : null;
          return im ? { src: im.currentSrc || im.src || "", nw: im.naturalWidth } : null;
        })(),
        backdrop: top,
        logoVisible: !logoWrap.hidden,
        logoSrc: logo.currentSrc || logo.src || "",
        logoNw: logo.naturalWidth,
        titleVisible: !title.hidden,
        titleText: title.textContent,
        overview: document.getElementById("hero-overview").textContent,
        meta: document.getElementById("hero-meta").textContent,
        focusRect: fr ? [fr.left, fr.top, fr.width, fr.height] : null,
        lampRect: lr ? [lr.left, lr.top, lr.width, lr.height] : null,
        viewportBottom: document.getElementById("wall-viewport").getBoundingClientRect().bottom,
        viewportTop: document.getElementById("wall-viewport").getBoundingClientRect().top,
      };
    }, {});

    if (process.env.SCROLL_BURST_SCREENSHOT) {
      await page.screenshot({ path: process.env.SCROLL_BURST_SCREENSHOT.replace(/(\.png)?$/, "-" + cfg.rate + "x" + cfg.cadence + "ms-" + rep + ".png") });
    }

    const failures = [];
    const check = (ok, msg) => {
      if (!ok) failures.push(msg);
    };
    check(pageErrors.length === 0, "page errors: " + pageErrors.join(" | "));
    check(dom.keys === SWEEP_KEYS, "keys delivered " + dom.keys + " != " + SWEEP_KEYS);
    check(dom.cards === ITEM_COUNT, "cards mounted " + dom.cards + " != " + ITEM_COUNT);
    check(dom.firstCardRetained, "first card DOM node was replaced during the sweep");
    check(dom.focusedCount === 1, "focused card count " + dom.focusedCount + " != 1");
    check(dom.focusedIdx !== 0 && dom.focusedIdx === wantIdx, "focused index " + dom.focusedIdx + " != " + wantIdx);
    check(!!dom.focusedImg && dom.focusedImg.nw > 0 && dom.focusedImg.src.indexOf(want.poster_path) >= 0, "focused poster not decoded: " + JSON.stringify(dom.focusedImg));
    check(!!dom.backdrop && dom.backdrop.nw > 0 && dom.backdrop.src.indexOf(want.backdrop_path) >= 0,
      "visible backdrop is not the focused title after " + DWELL_MS + " ms dwell: " + JSON.stringify(dom.backdrop) + " want " + want.backdrop_path);
    if (want.clearlogo_path) {
      check(dom.logoVisible && dom.logoNw > 0 && dom.logoSrc.indexOf(want.clearlogo_path) >= 0, "hero clearlogo is not the focused title: " + dom.logoSrc);
    } else {
      check(dom.titleVisible && !dom.logoVisible && dom.titleText === want.title, "hero title is not the focused title: " + dom.titleText);
    }
    check(dom.overview === want.overview, "hero overview is not the focused title's");
    check(dom.meta.indexOf(String(want.year)) >= 0 && dom.meta.indexOf("Ends at") >= 0, "hero meta missing year / Ends at: " + dom.meta);
    if (dom.focusRect && dom.lampRect) {
      const fcx = dom.focusRect[0] + dom.focusRect[2] / 2;
      const fcy = dom.focusRect[1] + dom.focusRect[3] / 2;
      const lcx = dom.lampRect[0] + dom.lampRect[2] / 2;
      const lcy = dom.lampRect[1] + dom.lampRect[3] / 2;
      const grow = dom.lampRect[2] - dom.focusRect[2];
      check(Math.abs(fcx - lcx) <= 1 && Math.abs(fcy - lcy) <= 1 && grow >= 6 && grow <= 12,
        "focus lamp does not frame the focused card: card " + JSON.stringify(dom.focusRect) + " lamp " + JSON.stringify(dom.lampRect));
      check(dom.focusRect[1] >= dom.viewportTop - 2 && dom.focusRect[1] + dom.focusRect[3] <= dom.viewportBottom + 2, "focused card is not scrolled into the wall viewport");
    } else {
      check(false, "focus lamp or focused card missing");
    }

    const windowEnd = dom.lastKeyAt + SCROLL_TAIL_MS;
    const deltas = dom.raf.filter((r) => r[0] >= dom.firstKeyAt && r[0] <= windowEnd).map((r) => r[1]).sort((a, b) => a - b);
    const long = dom.long.filter((l) => l[0] + l[1] >= dom.firstKeyAt && l[0] <= dom.lastKeyAt + DWELL_MS);
    const trace = analyzeTrace(traceEvents);
    const over = deltas.filter((d) => d > 20).length;
    // Backdrop work during the burst: how many times the shown layer changed, and how long
    // after the last key the focused title's backdrop was committed (-1: never observed).
    const swaps = dom.backdrops.filter((e) => e[0] >= dom.firstKeyAt && e[1]);
    const landed = swaps.find((e) => e[0] >= dom.lastKeyAt && e[1].indexOf(want.backdrop_path) >= 0);
    const backdropReqs = Object.keys(artByKind).reduce((n, k) => n + (k.indexOf("backdrop") === 0 ? artByKind[k] : 0), 0);
    return {
      failures,
      scroll_p95_ms: percentile(deltas, 0.95),
      scroll_p50_ms: percentile(deltas, 0.5),
      scroll_p99_ms: percentile(deltas, 0.99),
      scroll_max_ms: deltas.length ? deltas[deltas.length - 1] : 0,
      frames_over_budget_pct: deltas.length ? (over * 100) / deltas.length : 100,
      frames: deltas.length,
      long_task_count: long.length,
      max_long_task_ms: long.reduce((m, l) => Math.max(m, l[1]), 0),
      forced_layouts: trace.forcedLayouts,
      forced_style_recalcs: trace.forcedStyles,
      layout_count: (after.LayoutCount || 0) - (before.LayoutCount || 0),
      recalc_style_count: (after.RecalcStyleCount || 0) - (before.RecalcStyleCount || 0),
      script_ms: ((after.ScriptDuration || 0) - (before.ScriptDuration || 0)) * 1000,
      layout_ms: ((after.LayoutDuration || 0) - (before.LayoutDuration || 0)) * 1000,
      style_ms: ((after.RecalcStyleDuration || 0) - (before.RecalcStyleDuration || 0)) * 1000,
      task_ms: ((after.TaskDuration || 0) - (before.TaskDuration || 0)) * 1000,
      key_drain_ms: keyDrainMs,
      backdrop_swaps: swaps.length,
      backdrop_latency_ms: landed ? landed[0] - dom.lastKeyAt : -1,
      backdrop_requests: backdropReqs,
      poster_requests: artByKind.poster || 0,
      clearlogo_requests: artByKind.clearlogo || 0,
      host_spin_ms: hostSpin,
    };
  } catch (err) {
    await reportShellState(shell);
    throw err;
  } finally {
    await context.close();
  }
}

// ---------------- Cross-screen smoke tour (functional only, unthrottled) ----------------
// Walks Detail, the drawer, Search (on-screen keys + typed query) and Settings so the
// retained renderers and per-zone focus bookkeeping are exercised outside the wall too.
async function runTour(browser, origin, shared) {
  shared.runTag = "tour" + Date.now().toString(36);
  const shell = await openShell(browser, origin);
  const { context, page, cdp, pageErrors } = shell;
  const failures = [];
  const check = (ok, msg) => {
    if (!ok) failures.push(msg);
  };
  const settle = () => sleep(260);
  const dom = () => page.evaluate(() => {
    var q = function (sel) { return document.querySelectorAll(sel); };
    var vis = function (id) { return !document.getElementById(id).hidden; };
    var f = document.querySelector("#wall-grid .focused");
    var lamp = document.getElementById("wall-focus-lamp");
    var fr = f ? f.getBoundingClientRect() : null;
    var lr = lamp && !lamp.hidden ? lamp.getBoundingClientRect() : null;
    var focusedRow = document.querySelector("#settings-rows .settings-row.focused");
    return {
      browse: vis("view-browse"), detail: vis("view-detail"), search: vis("view-search"), settings: vis("view-settings"),
      drawer: vis("drawer"),
      drawerItems: Array.prototype.map.call(q("#drawer-nav > *"), function (el) { return el.textContent; }),
      drawerFocus: Array.prototype.map.call(q("#drawer-nav > *"), function (el) { return el.classList.contains("focused"); }).indexOf(true),
      focusedCounts: {
        wall: q("#wall-grid .focused").length, tabs: q("#tab-bar .focused").length, drawer: q("#drawer-nav .focused").length,
        detailActions: q("#detail-actions .focused").length, keyboard: q("#search-keyboard .focused").length,
        settingsRows: q("#settings-rows .focused").length, settingsTabs: q("#settings-tabs .focused").length,
      },
      wallFocusIdx: f ? parseInt(f.dataset.i, 10) : -1,
      wallCards: q("#wall-grid > *").length,
      wallLandscape: q("#wall-grid > .card-landscape").length,
      lampDelta: fr && lr ? [Math.abs(fr.left + fr.width / 2 - lr.left - lr.width / 2), Math.abs(fr.top + fr.height / 2 - lr.top - lr.height / 2)] : null,
      detailTitle: document.getElementById("detail-title").textContent,
      detailLogo: document.getElementById("detail-clearlogo").getAttribute("src") || "",
      detailActions: q("#detail-actions > *").length,
      searchCards: q("#search-grid > *").length,
      searchQuery: document.getElementById("search-input").value,
      activeFilters: q("#search-filters .active").length,
      settingsRow: focusedRow ? parseInt(focusedRow.dataset.i, 10) : -1,
      settingsRows: q("#settings-rows .settings-row").length,
      focusedAll: Array.prototype.map.call(q(".focused"), function (el) { return (el.parentNode.id || el.parentNode.className) + ">" + el.className + "[" + el.dataset.i + "]"; }),
    };
  });
  // Opens the drawer from wherever focus is and selects the section labelled `label`.
  const openSection = async (label) => {
    for (let i = 0; i < 12 && !(await dom()).drawer; i++) {
      await sendKey(cdp, "ArrowLeft");
      await settle();
    }
    let d = await dom();
    check(d.drawer && d.focusedCounts.drawer === 1, "drawer did not open with one focused row before " + label);
    const want = d.drawerItems.indexOf(label);
    check(want >= 0, "drawer has no `" + label + "` row: " + JSON.stringify(d.drawerItems));
    for (let i = 0; i < 12 && d.drawerFocus !== want && want >= 0; i++) {
      await sendKey(cdp, d.drawerFocus < want ? "ArrowDown" : "ArrowUp");
      await sleep(60);
      d = await dom();
    }
    await sendKey(cdp, "Enter");
    await sleep(700);
  };

  try {
    const feed = makeFeed("x", shared.runTag);
    const firstCard = await page.evaluateHandle(() => document.getElementById("wall-grid").children[0]);

    // Wall -> Detail (Hold OK) -> back: the wall and its focus survive untouched.
    await sendKey(cdp, "ArrowRight");
    await settle();
    const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 };
    await cdp.send("Input.dispatchKeyEvent", Object.assign({ type: "rawKeyDown" }, enter));
    await sleep(800);
    await cdp.send("Input.dispatchKeyEvent", Object.assign({ type: "keyUp" }, enter));
    await settle();
    let d = await dom();
    check(d.detail && !d.browse, "Hold OK did not open Detail");
    check(d.detailTitle === feed.items[1].title || d.detailLogo.indexOf(String(feed.items[1].ids.tmdb)) >= 0, "Detail is not the focused title: " + d.detailTitle);
    check(d.detailActions >= 1 && d.focusedCounts.detailActions === 1, "Detail actions need exactly one focused button, got " + d.focusedCounts.detailActions);
    await sendKey(cdp, "Escape");
    await sleep(500);
    d = await dom();
    check(d.browse && !d.detail, "Back did not return to the wall");
    check(d.wallCards === ITEM_COUNT && d.wallFocusIdx === 1 && d.focusedCounts.wall === 1, "wall focus lost across Detail: idx " + d.wallFocusIdx + ", cards " + d.wallCards);
    check(await page.evaluate((el) => document.getElementById("wall-grid").children[0] === el, firstCard), "wall cards were rebuilt across Detail");
    check(!!d.lampDelta && d.lampDelta[0] <= 1 && d.lampDelta[1] <= 1, "focus lamp off the card after Detail: " + JSON.stringify(d.lampDelta));

    // Search: on-screen keys issue one query; moving the key cursor keeps the result cards.
    await openSection("Search");
    d = await dom();
    check(d.search && !d.browse, "Search view not shown");
    check(d.focusedCounts.keyboard === 1 && d.focusedCounts.wall === 0, "Search keyboard needs exactly one focused key");
    shared.searchQueries.length = 0;
    await sendKey(cdp, "Enter");
    await sleep(120);
    await sendKey(cdp, "Enter");
    // The core queries per key ("a", then "aa"); wait for the last answer to be on screen.
    for (let i = 0; i < 80 && shared.searchQueries.indexOf("aa") < 0; i++) await sleep(50);
    await page.waitForFunction((n) => document.querySelectorAll("#search-grid > *").length === n, SEARCH_RESULTS, { timeout: 8000 }).catch(() => {});
    await sleep(500);
    d = await dom();
    check(d.searchCards === SEARCH_RESULTS, "search results not rendered: " + d.searchCards + " cards, queries " + JSON.stringify(shared.searchQueries));
    check(shared.searchQueries.join(",") === "a,aa", "on-screen keys should query once per key, got " + JSON.stringify(shared.searchQueries));
    check(d.activeFilters === 1, "search filters need exactly one active pill");
    const firstResult = await page.evaluateHandle(() => document.getElementById("search-grid").children[0]);
    await sendKey(cdp, "ArrowRight");
    await settle();
    d = await dom();
    check(d.focusedCounts.keyboard === 1, "key cursor move left " + d.focusedCounts.keyboard + " focused keys");
    check(await page.evaluate((el) => document.getElementById("search-grid").children[0] === el, firstResult), "search result cards were rebuilt by a key-cursor move");

    // Typed search (IME / keyboard): one debounced request for the final text.
    shared.searchQueries.length = 0;
    await page.evaluate(() => {
      var inp = document.getElementById("search-input");
      inp.value = "";
      inp.focus();
    });
    await page.keyboard.type("dune", { delay: 40 });
    await sleep(900);
    check(shared.searchQueries.length === 1 && shared.searchQueries[0] === "dune", "typed search should issue one debounced query for `dune`, got " + JSON.stringify(shared.searchQueries));
    await page.evaluate(() => document.getElementById("search-input").blur());
    await settle();

    // Settings: exactly one focused row, addressed by row index (group headers in between).
    await openSection("Settings");
    d = await dom();
    check(d.settings && !d.search && !d.browse, "Settings view not shown");
    d = await dom();
    if (process.env.SCROLL_BURST_DEBUG === "1") console.log("[tour] settings " + JSON.stringify(d));
    check(d.settingsRows > 1 && d.focusedCounts.settingsRows === 1, "Settings needs exactly one focused row, got " + d.focusedCounts.settingsRows + " (focused: " + JSON.stringify(d.focusedAll) + ")");
    const rowBefore = d.settingsRow;
    await sendKey(cdp, "ArrowDown");
    await settle();
    d = await dom();
    check(d.focusedCounts.settingsRows === 1 && d.settingsRow === rowBefore + 1, "Settings focus did not step one row: " + rowBefore + " -> " + d.settingsRow);

    // Back to Movies: the wall is reconciled to whatever the section shows, lamp on the card.
    await openSection("Movies");
    for (let i = 0; i < 3 && (await dom()).focusedCounts.wall === 0; i++) {
      await sendKey(cdp, "ArrowDown");
      await settle();
    }
    d = await dom();
    check(d.browse && !d.settings, "Movies view not shown after Settings");
    check(d.wallCards >= 1 && d.focusedCounts.wall === 1, "wall needs one focused card after returning: " + d.focusedCounts.wall + " of " + d.wallCards);
    check(!!d.lampDelta && d.lampDelta[0] <= 1 && d.lampDelta[1] <= 1, "focus lamp off the card after returning (landscape " + d.wallLandscape + "): " + JSON.stringify(d.lampDelta));
    check(pageErrors.length === 0, "page errors: " + pageErrors.join(" | "));
  } catch (err) {
    await reportShellState(shell);
    throw err;
  } finally {
    await context.close();
  }
  return failures;
}

const REPORTED = [
  "scroll_p95_ms", "long_task_count", "max_long_task_ms", "forced_layouts", "scroll_p50_ms", "scroll_p99_ms", "scroll_max_ms",
  "frames_over_budget_pct", "forced_style_recalcs", "layout_count", "recalc_style_count", "script_ms", "layout_ms", "style_ms",
  "task_ms", "key_drain_ms", "backdrop_swaps", "backdrop_latency_ms", "backdrop_requests", "poster_requests", "clearlogo_requests",
  "host_spin_ms",
];

function fmt(v) {
  return Number.isInteger(v) ? String(v) : v.toFixed(2);
}

async function main() {
  const { chromium } = loadPlaywright();
  const browser = await chromium.launch({
    executablePath: findChromium(),
    headless: true,
    args: [
      "--force-device-scale-factor=1",
      "--disable-background-timer-throttling",
      "--disable-renderer-backgrounding",
      "--disable-backgrounding-occluded-windows",
      "--autoplay-policy=no-user-gesture-required",
    ],
  });
  const shared = { runTag: "boot", feedRequests: 0, artRequests: 0, artByKind: {}, searchQueries: [] };
  let server = null;
  let failed = false;
  const summary = [];
  try {
    const pool = await generateArtworkPool(browser);
    console.log("artwork pool: " + POOL_SPECS.map((s) => s.key + " " + s.w + "x" + s.h + " ~" + Math.round(pool[s.key][0].length / 1024) + " KB x" + s.n).join(", "));
    server = await startServer(pool, shared);
    console.log("chromium " + browser.version() + ", shell + mock brain at " + server.origin + ", repeats=" + REPEATS + ", wall source=" + (WARM_RAIL ? "warm home rail + feed" : "feed page 1") +
      (ART_DELAY_MS ? ", art delay " + ART_DELAY_MS + " ms" : "") +
      (TUNE_OVERRIDES.length ? ", TUNE " + TUNE_OVERRIDES.map((t) => t.key + "=" + t.value).join(",") : ""));

    if (TOUR) {
      const tourFailures = await runTour(browser, server.origin, shared);
      console.log("TOUR detail/search/settings/drawer asserts=" + (tourFailures.length ? "FAIL" : "ok"));
      for (const f of tourFailures) {
        failed = true;
        console.log("ASSERT FAIL tour: " + f);
      }
    }

    for (const cfg of CONFIGS) {
      const runs = [];
      for (let rep = 1; rep <= REPEATS; rep++) {
        const r = await runOnce(browser, server.origin, shared, cfg, rep);
        runs.push(r);
        console.log("RUN cpu=" + cfg.rate + "x cadence=" + cfg.cadence + "ms rep=" + rep + " " +
          REPORTED.map((k) => k + "=" + fmt(r[k])).join(" ") + " frames=" + r.frames + " asserts=" + (r.failures.length ? "FAIL" : "ok"));
        for (const f of r.failures) {
          failed = true;
          console.log("ASSERT FAIL cpu=" + cfg.rate + "x cadence=" + cfg.cadence + "ms rep=" + rep + ": " + f);
        }
      }
      const med = {};
      for (const k of REPORTED) med[k] = median(runs.map((r) => r[k]));
      summary.push({ cfg, med });
    }
  } finally {
    await browser.close();
    if (server) await server.close();
  }

  for (const { cfg, med } of summary) {
    const suffix = cfg.primary ? "" : "_" + cfg.rate + "x_" + cfg.cadence + "ms";
    for (const k of REPORTED) console.log("METRIC " + k + suffix + "=" + fmt(med[k]));
  }
  console.log("mock brain served " + shared.feedRequests + " feed pages and " + shared.artRequests + " artwork requests");

  const primary = summary.find((s) => s.cfg.primary);
  if (STRICT && primary) {
    const m = primary.med;
    if (m.scroll_p95_ms > FRAME_BUDGET_MS + 0.5 || m.long_task_count > 0 || m.forced_layouts > 0) {
      console.log("BUDGET FAIL (strict): scroll_p95_ms=" + fmt(m.scroll_p95_ms) + " long_task_count=" + m.long_task_count + " forced_layouts=" + m.forced_layouts);
      failed = true;
    }
  }
  process.exitCode = failed ? 1 : 0;
}

main().catch((err) => {
  console.error(err && err.stack ? err.stack : err);
  process.exitCode = 2;
});
