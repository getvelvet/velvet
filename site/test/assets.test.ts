import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { CLA_MARKDOWN, CLA_SOURCE, CLA_TEXT_SHA256 } from "../src/cla/text.ts";
import { createApp } from "./helpers.ts";

const site = join(dirname(fileURLToPath(import.meta.url)), "..");
const repo = join(site, "..");
const pub = join(site, "public");

function walk(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    return statSync(path).isDirectory() ? walk(path) : [path];
  });
}

test("the bundled agreement matches its source file and its recorded hash", () => {
  const source = readFileSync(join(repo, CLA_SOURCE), "utf8");
  assert.equal(CLA_MARKDOWN, source);
  assert.equal(createHash("sha256").update(source).digest("hex"), CLA_TEXT_SHA256);
});

test("copied brand assets are byte-identical to their masters", () => {
  const pairs: [string, string][] = [
    ["assets/brand/velvet-wordmark-dark.svg", "assets/brand/velvet-wordmark-dark.svg"],
    ["assets/brand/velvet-lockup-dark.svg", "assets/brand/velvet-lockup-dark.svg"],
    ["assets/brand/velvet-mark-color.svg", "assets/brand/velvet-mark-color.svg"],
    ["assets/brand/velvet-favicon-32.svg", "assets/brand/velvet-favicon-32.svg"],
    ["web-remote/fonts/fraunces-variable.woff2", "assets/fonts/fraunces-variable.woff2"],
    ["web-remote/fonts/Fraunces-OFL.txt", "assets/fonts/Fraunces-OFL.txt"],
    ["web-remote/fonts/plus-jakarta-sans-variable.woff2", "assets/fonts/plus-jakarta-sans-variable.woff2"],
    ["web-remote/fonts/PlusJakartaSans-OFL.txt", "assets/fonts/PlusJakartaSans-OFL.txt"],
    ["web-remote/fonts/jetbrains-mono-variable.woff2", "assets/fonts/jetbrains-mono-variable.woff2"],
    ["web-remote/fonts/JetBrainsMono-OFL.txt", "assets/fonts/JetBrainsMono-OFL.txt"],
    ["docs/images/web-remote-compact.webp", "assets/screens/web-remote-compact.webp"],
    ["docs/images/remote-oxblood.webp", "assets/screens/remote-oxblood.webp"],
    ["docs/images/remote-bottle.webp", "assets/screens/remote-bottle.webp"],
    ["docs/images/remote-ochre.webp", "assets/screens/remote-ochre.webp"],
    ["docs/images/remote-rust.webp", "assets/screens/remote-rust.webp"],
    ["docs/images/remote-teal.webp", "assets/screens/remote-teal.webp"],
  ];
  for (const [master, copy] of pairs) {
    assert.ok(readFileSync(join(repo, master)).equals(readFileSync(join(pub, copy))), copy);
  }
});

test("sync-assets.sh --check reports the checked-in assets as current", () => {
  const result = spawnSync("bash", ["scripts/sync-assets.sh", "--check"], { cwd: site, encoding: "utf8" });
  assert.equal(result.status, 0, result.stdout + result.stderr);
});

test("every asset a page references exists on disk", async () => {
  const app = createApp();
  const pages = await Promise.all(["/", "/away", "/cla", "/nope"].map(async (path) => (await app.request(path)).text()));
  const css = readFileSync(join(pub, "assets/site.css"), "utf8");
  const referenced = new Set<string>();
  for (const page of pages) for (const match of page.matchAll(/(?:src|href|content)="(?:https:\/\/getvelvet\.tv)?(\/assets\/[^"?#]+)/g)) referenced.add(match[1]!);
  for (const match of css.matchAll(/url\(["']?([^"')?#]+)/g)) {
    const target = match[1]!;
    referenced.add(target.startsWith("/") ? target : `/assets/${target.replace(/^\.\//, "")}`);
  }
  assert.ok(referenced.size >= 8, "found the asset references");
  for (const path of referenced) assert.ok(existsSync(join(pub, path)), `${path} is referenced but missing`);
});

test("nothing private or oversized is published", () => {
  const files = walk(pub).map((path) => relative(pub, path));
  for (const file of files) {
    assert.ok(!/(^|\/)\.(?!well-known)/.test(file) || file === "_headers", `${file} looks like a dotfile`);
    assert.ok(!/\.(map|ts|md|sql|toml|env|vars|pem|key)$/i.test(file), `${file} should not be public`);
    assert.ok(statSync(join(pub, file)).size < 600_000, `${file} is larger than 600 KB`);
  }
  const total = files.reduce((sum, file) => sum + statSync(join(pub, file)).size, 0);
  assert.ok(total < 2_500_000, `public/ weighs ${total} bytes`);
});

test("stylesheet and script stay inside the brand and CSP rules", () => {
  const css = readFileSync(join(pub, "assets/site.css"), "utf8");
  const remoteCss = readFileSync(join(repo, "web-remote/styles.css"), "utf8");
  const js = readFileSync(join(pub, "assets/site.js"), "utf8");
  const feltJs = readFileSync(join(pub, "assets/felt.js"), "utf8");
  const showcaseJs = readFileSync(join(pub, "assets/showcase.js"), "utf8");
  const cssNoComments = css.replace(/\/\*[\s\S]*?\*\//g, "");

  // Velvet v3 Nap × Oxblood: canonical 5-dye tokens stay in parity with web-remote/styles.css.
  const canonicalHexes = [
    "#5c1420", "#3d0c15", "#7a1e2e", "#24070d", "#c45c6c",
    "#245940", "#184332", "#337958", "#0f2b1f", "#52a87e",
    "#8f5614", "#673c0d", "#b36e1e", "#3e2206", "#cf8a36",
    "#8a321c", "#602011", "#ae4328", "#381108", "#d4694e",
    "#1a5263", "#113946", "#266e83", "#0a232c", "#499eb8",
  ];
  for (const hex of canonicalHexes) {
    assert.ok(remoteCss.toLowerCase().includes(hex), `remote styles carry ${hex}`);
    assert.ok(cssNoComments.toLowerCase().includes(hex), `site.css carries canonical dye token ${hex}`);
  }
  // Progressive enhancement: tab bar stays hidden without JS and opens only under html.js.
  assert.match(cssNoComments, /\.tablist\s*\{\s*display:\s*none;/, "no-JS hides dead install tab bar");
  assert.match(cssNoComments, /html\.js\s+\.tablist\s*\{/, "html.js enables the install tab bar");
  // Retired v1 burgundy / iris and pure #fff remain banned (Quiet Champagne #E9DABB is the approved lamp token).
  assert.ok(!/#(?:4e121d|22080d|836ee5|8f7df0|ffffff)\b|#fff(?![0-9a-f])/i.test(cssNoComments), "no retired v1 hexes or pure white");
  assert.ok(!/@import|https?:\/\//i.test(cssNoComments), "no remote stylesheets or fonts");
  assert.ok(!/\beval\(|new Function|innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(js), "no script-injection sinks in site.js");
  assert.ok(!/\beval\(|new Function|innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(feltJs), "no script-injection sinks in felt.js");
  assert.ok(!/\beval\(|new Function|innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(showcaseJs), "no script-injection sinks in showcase.js");
});

test("every image candidate a page offers exists on disk", async () => {
  const html = await (await createApp().request("/")).text();
  const srcsets = [...html.matchAll(/ (?:data-)?srcset="([^"]+)"/g)].flatMap((match) => match[1]!.split(",").map((entry) => entry.trim().split(/\s+/)[0]!));
  // The stage's posters, backdrops, and phone are sized for their slot and offered as plain `src`.
  const sources = [...html.matchAll(/<img\b[^>]* src="([^"]+)"/g)].map((match) => match[1]!);
  assert.ok(sources.length >= 13, "found the stage's six posters, six backdrops, and the phone");
  const candidates = [...sources, ...srcsets];
  for (const url of candidates) assert.ok(existsSync(join(pub, url.replace(/[?#].*$/, ""))), `${url} is offered but missing`);
  // The phone-width copies exist to be small: each one has to beat its master by a wide margin.
  for (const name of ["browse", "source-picker", "detail-trailer", "playback-osd", "settings-subtitles"]) {
    const small = statSync(join(pub, `assets/screens/${name}-960.webp`)).size;
    const full = statSync(join(pub, `assets/screens/${name}.webp`)).size;
    assert.ok(small < full * 0.6, `${name}-960.webp (${small} B) is not much smaller than its master (${full} B)`);
  }
});

test("the stylesheet holds up on a touch screen", () => {
  const css = readFileSync(join(pub, "assets/site.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

  // A hover style outside a hover-capable query sticks after a tap on a phone.
  let depth = 0;
  const open: boolean[] = [];
  let prelude = "";
  for (const char of css) {
    if (char === "{") {
      const hoverQuery = /@media[^{]*\(hover:\s*hover\)/.test(prelude);
      if (/:hover/.test(prelude)) assert.ok(open.some(Boolean), `"${prelude.trim()}" applies hover styles to touch screens`);
      open.push(hoverQuery);
      depth += 1;
      prelude = "";
    } else if (char === "}") {
      open.pop();
      depth -= 1;
      prelude = "";
    } else if (char === ";" ) {
      prelude = "";
    } else {
      prelude += char;
    }
  }
  assert.equal(depth, 0, "braces balance");

  // iOS zooms the page into any field whose text is under 16px, and does not zoom back out.
  const awayInput = /\.away-input\s*\{[^}]*\}/.exec(css)?.[0] ?? "";
  const size = /font:\s*\d+\s+(\d+(?:\.\d+)?)px/.exec(awayInput)?.[1];
  assert.ok(size !== undefined && Number(size) >= 16, `the away address field is ${size}px; it needs 16px or more`);

  assert.match(css, /-webkit-tap-highlight-color:\s*transparent/, "no grey flash on tap");
  assert.match(css, /-webkit-text-size-adjust:\s*100%/, "no font inflation in landscape");
  assert.match(css, /min-height:\s*100svh/, "the page fits the visible viewport, not the tallest one");
  assert.match(css, /env\(safe-area-inset-left/, "content pads away from a landscape notch");
  assert.ok(!/user-select:\s*none[^}]*\}/.test(/(?:^|\})\s*(?:html|body)\s*\{[^}]*\}/.exec(css)?.[0] ?? ""), "page text stays selectable");
});

test("the wrangler config carries no secrets and has a valid D1 database id", () => {
  const toml = readFileSync(join(site, "wrangler.toml"), "utf8");
  assert.match(toml, /database_id = "(?:REPLACE_WITH_D1_DATABASE_ID|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})"/);
  assert.match(toml, /compatibility_date = "2026-01-01"/);
  const vars = toml.slice(toml.indexOf("[vars]"));
  for (const secret of ["GITHUB_APP_PRIVATE_KEY", "GITHUB_WEBHOOK_SECRET", "GITHUB_CLIENT_SECRET", "GITHUB_OAUTH_CLIENT_SECRET", "TURNSTILE_SECRET_KEY", "SESSION_SECRET", "IP_HASH_SALT"]) {
    assert.ok(!new RegExp(`^\\s*${secret}\\s*=`, "m").test(vars), `${secret} must be a wrangler secret, not a var`);
  }
  assert.ok(!/BEGIN [A-Z ]*PRIVATE KEY/.test(toml));
});
