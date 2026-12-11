import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import worker from "../src/index.ts";
import { SITEMAP_PATHS } from "../src/agent-docs.ts";
import {
  PROFILE_SKILL_DESCRIPTION,
  PROFILE_SKILL_MD,
  PROFILE_SKILL_NAME,
  PROFILE_SKILL_SHA256,
  SKILL_DESCRIPTION,
  SKILL_MD,
  SKILL_NAME,
  SKILL_SHA256,
} from "../src/skill-text.ts";
import { createApp } from "./helpers.ts";

const site = join(dirname(fileURLToPath(import.meta.url)), "..");
const MARKDOWN = "text/markdown; charset=utf-8";
const sha256 = (text: string) => createHash("sha256").update(text, "utf8").digest("hex");

test("src/skill-text.ts stays in sync with skills/velvet-setup/SKILL.md and skills/velvet-profile/SKILL.md", () => {
  const setupSource = readFileSync(join(site, "..", "skills/velvet-setup/SKILL.md"), "utf8").replace(/\r\n/g, "\n").trim() + "\n";
  assert.equal(SKILL_MD, setupSource, "run npm run gen-skill");
  assert.equal(SKILL_SHA256, sha256(setupSource));
  assert.equal(SKILL_NAME, "velvet-setup");
  assert.ok(SKILL_DESCRIPTION.length > 0 && SKILL_DESCRIPTION.length <= 1024);

  const profileSource = readFileSync(join(site, "..", "skills/velvet-profile/SKILL.md"), "utf8").replace(/\r\n/g, "\n").trim() + "\n";
  assert.equal(PROFILE_SKILL_MD, profileSource, "run npm run gen-skill");
  assert.equal(PROFILE_SKILL_SHA256, sha256(profileSource));
  assert.equal(PROFILE_SKILL_NAME, "velvet-profile");
  assert.ok(PROFILE_SKILL_DESCRIPTION.length > 0 && PROFILE_SKILL_DESCRIPTION.length <= 1024);

  const check = spawnSync(process.execPath, ["scripts/gen-skill.mjs", "--check"], { cwd: site, encoding: "utf8" });
  assert.equal(check.status, 0, check.stderr);
});

test("GET /llms.txt gives an agent everything to install, set up, and connect Velvet", async () => {
  const app = createApp({ DOWNLOADER_CODE: "3545682" });
  const response = await app.request("/llms.txt");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), MARKDOWN);
  assert.equal(response.headers.get("Cache-Control"), "public, max-age=300");
  assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
  const body = await response.text();
  assert.match(body, /^# Velvet\n\n> \S/, "llms.txt opens with an H1 and a summary quote");
  for (const needle of [
    "curl -fsSL https://getvelvet.tv/install.sh | bash",
    "irm https://getvelvet.tv/install.ps1 | iex",
    "VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d",
    "/data/plugins",
    "velvet-brain setup --non-interactive --json",
    "plugin install https://github.com/getvelvet/provider-pack/releases/latest/download/velvet-provider-pack.tar.gz",
    "claude mcp add velvet --scope user -- velvet-brain mcp",
    "Claude Desktop",
    "[mcp_servers.velvet]",
    "~/.cursor/mcp.json",
    "~/.gemini/settings.json",
    "opencode.json",
    "`354 5682`",
    "getvelvet.tv/apk",
    "tv.getvelvet",
    "sideload-webos.sh --ipk velvet-webos.ipk --tv <tv-ip>",
    "https://getvelvet.tv/away",
    "Golden Secret Rule",
    "https://getvelvet.tv/llms-full.txt",
    "https://getvelvet.tv/SKILL.md",
    "https://getvelvet.tv/PROFILE.md",
    "https://github.com/getvelvet/velvet/blob/master/docs/AGENT-SETUP.md",
  ]) {
    assert.ok(body.includes(needle), `llms.txt mentions ${needle}`);
  }
  assert.ok(body.length < 12_000, `llms.txt stays crisp (${body.length} chars)`);
  assert.equal(app.github.calls.length, 0);
});

test("the Downloader code in /llms.txt follows DOWNLOADER_CODE, and the address always works", async () => {
  const body = await (await createApp({ DOWNLOADER_CODE: "" }).request("/llms.txt")).text();
  assert.ok(body.includes("enter the address `getvelvet.tv/apk`"));
  assert.ok(!body.includes("354 5682"));
});

test("GET /llms-full.txt stands alone, with the whole playbook embedded", async () => {
  const response = await createApp().request("/llms-full.txt");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), MARKDOWN);
  assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
  const body = await response.text();
  assert.ok(body.includes(SKILL_MD), "embeds SKILL.md verbatim");
  for (const heading of ["## Quick start", "## Install layouts", "## CLI reference", "## MCP reference", "## Add a screen", "## Away from home"]) {
    assert.ok(body.includes(`\n${heading}\n`), heading);
  }
  // The fence around the skill is longer than any fence inside it, so it cannot close early.
  const fence = /^(`{4,})markdown\n/m.exec(body)?.[1];
  assert.ok(fence && !SKILL_MD.includes(fence));
  assert.ok(body.endsWith(`${fence}\n`));
});

test("GET /llms-full.txt documents every MCP tool declared in velvet-mcp/src/schema.rs", async () => {
  const schemaSrc = readFileSync(join(site, "..", "crates/velvet-mcp/src/schema.rs"), "utf8");
  const toolNames = [...schemaSrc.matchAll(/tool\(\s*"(velvet_[a-z0-9_]+)"/g)].map((m) => m[1]!);
  assert.ok(toolNames.length >= 22, `found ${toolNames.length} MCP tools in schema.rs`);
  const body = (await (await createApp().request("/llms-full.txt")).text()).replace(SKILL_MD, "");
  for (const name of toolNames) {
    assert.ok(body.includes(`\`${name}\``), `/llms-full.txt documents MCP tool ${name}`);
  }
});

test("agent documents leave no unfilled placeholder and no stray escape", async () => {
  for (const path of ["/llms.txt", "/llms-full.txt"]) {
    const body = (await (await createApp().request(path)).text()).replace(SKILL_MD, "");
    assert.ok(!/\$\{|undefined|\[object/.test(body), path);
    assert.ok(!body.includes("\\`"), `${path}: no escaped backticks leaked out of the template`);
  }
});

test("GET /SKILL.md, /PROFILE.md, and their well-known twins serve each skill byte for byte", async () => {
  for (const [path, expected] of [
    ["/SKILL.md", SKILL_MD],
    [`/.well-known/agent-skills/${SKILL_NAME}/SKILL.md`, SKILL_MD],
    ["/PROFILE.md", PROFILE_SKILL_MD],
    [`/.well-known/agent-skills/${PROFILE_SKILL_NAME}/SKILL.md`, PROFILE_SKILL_MD],
  ] as const) {
    const response = await createApp().request(path);
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("Content-Type"), MARKDOWN);
    assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
    assert.equal(await response.text(), expected);
  }
});

test("the Agent Skills index describes both skills, and each digest matches what its url serves", async () => {
  const app = createApp();
  const response = await app.request("/.well-known/agent-skills/index.json");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), "application/json; charset=utf-8");
  const index = JSON.parse(await response.text()) as { $schema: string; skills: Record<string, string>[] };
  assert.equal(index.$schema, "https://schemas.agentskills.io/discovery/0.2.0/schema.json");
  assert.deepEqual(index.skills, [
    { name: "velvet-setup", type: "skill-md", description: SKILL_DESCRIPTION, url: "https://getvelvet.tv/SKILL.md", digest: `sha256:${SKILL_SHA256}` },
    { name: "velvet-profile", type: "skill-md", description: PROFILE_SKILL_DESCRIPTION, url: "https://getvelvet.tv/PROFILE.md", digest: `sha256:${PROFILE_SKILL_SHA256}` },
  ]);
  for (const skill of index.skills) {
    const served = await (await app.request(new URL(skill.url!).pathname)).text();
    assert.equal(`sha256:${sha256(served)}`, skill.digest, skill.name);
  }
});

test("GET /sitemap.xml lists the public pages, each of which answers 200, and robots.txt points at it", async () => {
  const app = createApp();
  const response = await app.request("/sitemap.xml");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), "application/xml; charset=utf-8");
  const xml = await response.text();
  assert.ok(xml.startsWith('<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'));
  const locs = [...xml.matchAll(/<url><loc>([^<]+)<\/loc><\/url>/g)].map((match) => match[1]!);
  assert.deepEqual(locs, ["/", "/for", "/for/stremio", "/for/debrid", "/for/jellyfin", "/for/plex", "/for/kodi", "/for/local-libraries", "/away", "/cla", "/llms.txt", "/llms-full.txt", "/SKILL.md", "/PROFILE.md"].map((path) => `https://getvelvet.tv${path}`));
  assert.equal(SITEMAP_PATHS.length, locs.length);
  for (const loc of locs) assert.equal((await app.request(new URL(loc).pathname)).status, 200, loc);

  const robots = await app.request("/robots.txt");
  assert.equal(robots.headers.get("Content-Type"), "text/plain; charset=utf-8");
  assert.equal(await robots.text(), "User-agent: *\nDisallow: /api/\n\nSitemap: https://getvelvet.tv/sitemap.xml\n");
});

test("agent routes are read-only and answer HEAD without a body", async () => {
  const app = createApp();
  for (const path of ["/llms.txt", "/llms-full.txt", "/SKILL.md", "/PROFILE.md", "/.well-known/agent-skills/index.json", "/.well-known/agent-skills/velvet-setup/SKILL.md", "/.well-known/agent-skills/velvet-profile/SKILL.md", "/sitemap.xml", "/robots.txt"]) {
    assert.equal((await app.request(path, { method: "POST" })).status, 405, path);
    const head = await worker.fetch(new Request(`https://getvelvet.tv${path}`, { method: "HEAD" }), app.env);
    assert.equal(head.status, 200, path);
    assert.ok(head.headers.get("Content-Type"), path);
    assert.equal(await head.text(), "", path);
  }
});

test("/ and /away answer in Markdown only to clients that ask for it, and always Vary on Accept", async () => {
  const app = createApp();
  const markdown = [
    "text/markdown",
    "TEXT/Markdown",
    "text/markdown, text/html;q=0.9",
    "text/html;q=0.8, text/markdown;q=0.9",
    "text/markdown, text/html, */*",
    "text/markdown;variant=GFM;q=0.5",
    "text/markdown, */*;q=0.1",
  ];
  const html = [
    undefined,
    "",
    "*/*",
    "text/*",
    "text/html",
    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
    "text/html, text/markdown;q=0.9",
    "text/markdown;q=0",
    "text/markdown;q=0, */*",
    "text/markdown;q=banana",
    "text/markdown-ish",
  ];
  for (const path of ["/", "/away"]) {
    for (const [accepts, type] of [[markdown, MARKDOWN], [html, "text/html; charset=utf-8"]] as const) {
      for (const accept of accepts) {
        const response = await app.request(path, accept === undefined ? {} : { headers: { Accept: accept } });
        assert.equal(response.status, 200);
        assert.equal(response.headers.get("Content-Type"), type, `${path} with Accept: ${accept}`);
        assert.equal(response.headers.get("Vary"), "Accept", `${path} with Accept: ${accept}`);
        assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
      }
    }
  }
  const home = await (await app.request("/", { headers: { Accept: "text/markdown" } })).text();
  assert.match(home, /^# Velvet\n/);
  assert.ok(home.includes("curl -fsSL https://getvelvet.tv/install.sh | bash") && home.includes("https://getvelvet.tv/llms.txt"));
  assert.ok(!/<(?:html|div|p)\b/.test(home));
  const away = await (await app.request("/away", { headers: { Accept: "text/markdown" } })).text();
  assert.match(away, /^# Reach Velvet away from home\n/);
  assert.ok(away.includes("tailscale_url") && away.includes("Never port-forward 7420"));
});

test("content negotiation leaves other routes and methods alone", async () => {
  const app = createApp();
  const headers = { Accept: "text/markdown" };
  assert.match((await app.request("/cla", { headers })).headers.get("Content-Type") ?? "", /^text\/html/);
  assert.equal((await app.request("/nope", { headers })).status, 404);
  assert.equal((await app.request("/", { method: "POST", headers })).status, 405);
});

test("HTML pages advertise the Markdown index", async () => {
  const app = createApp();
  for (const path of ["/", "/away", "/cla"]) {
    const html = await (await app.request(path)).text();
    assert.ok(html.includes('<link rel="alternate" type="text/markdown" href="/llms.txt" title="Markdown index for AI agents">'), path);
  }
});
