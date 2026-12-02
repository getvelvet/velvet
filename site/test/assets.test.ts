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
    ["assets/brand/velvet-mark-color.svg", "assets/brand/velvet-mark-color.svg"],
    ["assets/brand/velvet-favicon-32.svg", "assets/brand/velvet-favicon-32.svg"],
    ["web-remote/fonts/inter-variable.woff2", "assets/fonts/inter-variable.woff2"],
  ];
  for (const [master, copy] of pairs) {
    assert.ok(readFileSync(join(repo, master)).equals(readFileSync(join(pub, copy))), copy);
  }
});

test("sync-assets.sh --check reports the checked-in assets as current", () => {
  const result = spawnSync("bash", [join(site, "scripts/sync-assets.sh"), "--check"], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stdout + result.stderr);
});

test("every asset a page references exists on disk", async () => {
  const app = createApp();
  const pages = await Promise.all(["/", "/cla", "/nope"].map(async (path) => (await app.request(path)).text()));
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
  const js = readFileSync(join(pub, "assets/site.js"), "utf8");
  // Oxblood is atmosphere only: it may tint gradients, never text, borders, or buttons.
  for (const match of css.matchAll(/([a-z-]+)\s*:\s*[^;{}]*#(?:5c1420|4e121d|22080d)[^;{}]*/gi)) {
    assert.ok(/^(--[a-z0-9-]+|background|background-image)$/i.test(match[1]!), `oxblood used in ${match[1]}`);
  }
  assert.ok(!/@import|https?:\/\//i.test(css.replace(/\/\*[\s\S]*?\*\//g, "")), "no remote stylesheets or fonts");
  assert.ok(!/\beval\(|new Function|innerHTML|document\.write/.test(js), "no script-injection sinks");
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
