import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { createApp, bodyOf } from "./helpers.ts";

const APK = "https://github.com/0xBreadguy/velvet/releases/latest/download/velvet-tv.apk";

test("GET / renders the showcase with the headline, install tabs, and real captures", async () => {
  const app = createApp();
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(response.headers.get("Content-Type") ?? "", /^text\/html; charset=utf-8/);
  const html = await response.text();
  assert.match(html, /Private living-room cinema\. <span class="hero-line">Zero transcode, pure signal\.<\/span>/);
  assert.match(html, /role="tablist" aria-label="Install method"/);
  assert.equal(html.match(/role="tab" /g)?.length, 4);
  assert.equal(html.match(/role="tabpanel"/g)?.length, 4);
  for (const id of ["agent", "docker", "binary", "tv"]) {
    assert.match(html, new RegExp(`id="tab-${id}" aria-controls="install-${id}"`));
    assert.match(html, new RegExp(`id="install-${id}" aria-labelledby="tab-${id}"`));
  }
  assert.ok(html.includes("npx skills add 0xBreadguy/velvet --skill velvet-setup"));
  assert.ok(html.includes("docker compose up -d"));
  assert.ok(html.includes("curl -fsSL https://getvelvet.tv/install.sh | bash"));
  assert.ok(html.includes("getvelvet.tv/apk"));
  assert.ok(html.includes("adb install -r velvet-tv.apk"));
  for (const shot of ["browse", "detail-trailer", "playback-osd", "web-remote-compact"]) assert.ok(html.includes(`/assets/screens/${shot}.webp`));
  assert.ok(html.includes("https://github.com/sponsors/0xBreadguy"));
  assert.ok(html.includes("https://github.com/0xBreadguy/velvet/blob/master/LICENSE"));
  assert.ok(html.includes("https://github.com/0xBreadguy/velvet/blob/master/docs/legal/TRADEMARK.md"));
  assert.ok(html.includes("https://github.com/0xBreadguy/velvet/blob/master/.github/SECURITY.md"));
  assert.ok(html.includes('href="/cla"'));
  assert.equal(app.github.calls.length, 0, "the home page makes no outbound request");
});

test("GET / V1 Preview renders hardware-truth proof, phone Watch Here, LG webOS preview, and shipped ledger", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes("/assets/screens/source-picker.webp"));
  assert.ok(html.includes("/assets/screens/settings-subtitles.webp"));
  assert.ok(html.includes("Optical native") && html.includes("Heavy for optical") && html.includes("Audio unverified"));
  assert.ok(html.includes("Night mix") && html.includes("Subtitles from the MKV itself"));
  assert.ok(html.includes("scripts/sideload-webos.sh --tv &lt;tv-ip&gt;"));
  assert.ok(html.includes("Shipped in V1 Preview"));
});

test("brand rule: pages carry the wordmark in navigation and never the Parted Curtain V in content", async () => {
  const app = createApp();
  for (const path of ["/", "/cla", "/missing"]) {
    const html = await (await app.request(path)).text();
    assert.equal(html.match(/velvet-wordmark-dark\.svg/g)?.length, 1, `${path} shows the wordmark once`);
    assert.ok(!html.includes("velvet-mark-"), `${path} must not place the V symbol in the page`);
    assert.ok(html.includes('rel="icon" href="/assets/brand/velvet-favicon-32.svg"'), `${path} uses the V only as its favicon`);
  }
});

test("HTML responses carry a strict content security policy and no inline script", async () => {
  const app = createApp();
  const response = await app.request("/");
  const csp = response.headers.get("Content-Security-Policy") ?? "";
  assert.match(csp, /default-src 'none'/);
  assert.match(csp, /frame-ancestors 'none'/);
  assert.match(csp, /script-src 'self' https:\/\/challenges\.cloudflare\.com/);
  assert.ok(!csp.includes("unsafe-inline"));
  assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
  const html = await response.text();
  assert.ok(!/<script(?![^>]*\bsrc=)/.test(html), "every script tag is external");
  assert.ok(!/\sstyle="/.test(html), "no inline style attributes");
});

test("the Downloader code shows Coming soon until DOWNLOADER_CODE is a valid code", async () => {
  assert.match(await (await createApp().request("/")).text(), /<dd class="code-pending" id="downloader-code">Coming soon<\/dd>/);
  assert.match(await (await createApp({ DOWNLOADER_CODE: "482913" }).request("/")).text(), /<dd class="code-digits" id="downloader-code">482 913<\/dd>/);
  for (const bad of ["<script>", "12ab56", "1", "123456789"]) {
    const html = await (await createApp({ DOWNLOADER_CODE: bad }).request("/")).text();
    assert.match(html, /Coming soon/);
    assert.ok(!html.includes("<script>alert"));
  }
});

test("GET /apk is a 302 straight to the latest release APK, never cached and never proxied", async () => {
  const app = createApp();
  for (const method of ["GET", "HEAD"]) {
    const response = await app.request("/apk", { method });
    assert.equal(response.status, 302);
    assert.equal(response.headers.get("Location"), APK);
    assert.equal(response.headers.get("Cache-Control"), "no-store");
    assert.equal(await response.text(), "");
  }
  assert.equal(app.github.calls.length, 0, "a redirect makes no upstream request");
  assert.equal((await app.request("/apk", { method: "POST" })).status, 405);
});

test("GET /install.sh serves a shell script with the documented headers", async () => {
  const response = await createApp().request("/install.sh");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), "text/x-shellscript; charset=utf-8");
  assert.equal(response.headers.get("Cache-Control"), "public, max-age=300");
  const script = await response.text();
  assert.ok(script.startsWith("#!/usr/bin/env bash\n"));
  assert.ok(script.includes("https://github.com/0xBreadguy/velvet/releases/latest/download"));
  for (const target of ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin"]) assert.ok(script.includes(target));
  assert.ok(script.includes("sha256sum -c -") && script.includes("shasum -a 256 -c -"));
  for (const step of ["velvet-brain init", "velvet-brain service install", "velvet-brain setup-url"]) assert.ok(script.includes(step));
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`));
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bash_profile`));
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc`));
  assert.ok(script.indexOf("sha256sum -c -") < script.indexOf("tar xzf"), "the checksum is verified before unpacking");
  assert.ok(!script.includes("sudo "));
});

test("the served /install.sh passes bash -n", async () => {
  const script = await (await createApp().request("/install.sh")).text();
  const result = spawnSync("bash", ["-n"], { input: script, encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
});

// ---- Functional run of the served script against a local release fixture ---------------------

function sha256(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function fixture(platform = "Linux x86_64") {
  const root = mkdtempSync(join(tmpdir(), "velvet-install-"));
  const release = join(root, "release");
  const home = join(root, "home");
  const bin = join(root, "bin");
  const name = "velvet-brain-x86_64-unknown-linux-gnu";
  mkdirSync(join(release, name, "plugins"), { recursive: true });
  mkdirSync(home);
  mkdirSync(bin);
  writeFileSync(join(release, name, "velvet-brain"), "#!/bin/sh\necho fixture-brain\n");
  writeFileSync(join(release, name, "plugins", "tmdb.component.wasm"), "wasm");
  writeFileSync(join(release, name, "velvet.example.toml"), "[brain]\n");
  assert.equal(spawnSync("tar", ["-C", release, "-czf", join(release, `${name}.tar.gz`), name]).status, 0);
  rmSync(join(release, name), { recursive: true });
  // A stand-in uname pins the platform so the test behaves the same on any host.
  writeFileSync(join(bin, "uname"), `#!/bin/sh\necho "${platform}"\n`);
  chmodSync(join(bin, "uname"), 0o755);
  const tarball = join(release, `${name}.tar.gz`);
  const writeSums = (hash: string) =>
    writeFileSync(join(release, "SHA256SUMS.txt"), `${"0".repeat(64)}  velvet-tv.apk\n${hash}  ${name}.tar.gz\n`);
  writeSums(sha256(tarball));
  const tmp = join(root, "tmp");
  mkdirSync(tmp);
  return { root, release, home, bin, tmp, writeSums, tarball };
}

async function runInstaller(fx: ReturnType<typeof fixture>) {
  const script = await (await createApp().request("/install.sh")).text();
  return spawnSync("bash", ["-s"], {
    input: script,
    encoding: "utf8",
    env: { PATH: `${fx.bin}:${process.env.PATH}`, HOME: fx.home, TMPDIR: fx.tmp, VELVET_RELEASE_BASE: pathToFileURL(fx.release).href },
  });
}

test("install.sh installs the brain, symlink, and plugins when the checksum matches", async () => {
  const fx = fixture();
  try {
    const result = await runInstaller(fx);
    assert.equal(result.status, 0, result.stderr);
    const brain = join(fx.home, ".local/bin/velvet-brain");
    assert.ok(existsSync(brain));
    assert.equal(lstatSync(brain).mode & 0o777, 0o755);
    assert.equal(readlinkSync(join(fx.home, ".local/bin/velvet")), "velvet-brain");
    assert.ok(existsSync(join(fx.home, ".local/share/velvet/plugins/tmdb.component.wasm")));
    assert.ok(existsSync(join(fx.home, ".local/share/velvet/velvet.example.toml")));
    assert.match(result.stdout, /checksum verified/);
    assert.match(result.stdout, /velvet-brain init --config/);
    assert.match(result.stdout, /velvet-brain service install --config/);
    assert.match(result.stdout, /velvet-brain setup-url --config/);
    assert.deepEqual(readdirSync(fx.tmp), [], "the download directory is removed on exit");
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("install.sh refuses to unpack on a checksum mismatch or a missing checksum entry", async () => {
  for (const tamper of ["mismatch", "missing", "altered-tarball"] as const) {
    const fx = fixture();
    try {
      if (tamper === "mismatch") fx.writeSums("f".repeat(64));
      if (tamper === "missing") writeFileSync(join(fx.release, "SHA256SUMS.txt"), `${"0".repeat(64)}  velvet-tv.apk\n`);
      if (tamper === "altered-tarball") writeFileSync(fx.tarball, Buffer.concat([readFileSync(fx.tarball), Buffer.from("x")]));
      const result = await runInstaller(fx);
      assert.equal(result.status, 1, `${tamper}: ${result.stdout}`);
      assert.match(result.stderr, /Nothing was installed/);
      assert.ok(!existsSync(join(fx.home, ".local/bin/velvet-brain")), `${tamper}: nothing may be installed`);
      assert.ok(!existsSync(join(fx.home, ".local")), `${tamper}: no directories are created before verification`);
      assert.deepEqual(readdirSync(fx.tmp), [], `${tamper}: the download directory is removed on exit`);
    } finally {
      rmSync(fx.root, { recursive: true, force: true });
    }
  }
});

test("install.sh stops on a platform without a prebuilt binary", async () => {
  const fx = fixture("FreeBSD amd64");
  try {
    const result = await runInstaller(fx);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /no prebuilt binary for FreeBSD amd64/);
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("unknown paths return a branded 404, and API misses return JSON", async () => {
  const app = createApp();
  const page = await app.request("/nope");
  assert.equal(page.status, 404);
  assert.match(await page.text(), /Nothing is showing here\./);
  const api = await app.request("/api/nope");
  assert.equal(api.status, 404);
  assert.deepEqual(await bodyOf(api), { ok: false, error: "not_found" });
});

test("routes reject the wrong method", async () => {
  const app = createApp();
  assert.equal((await app.request("/api/cla/sign")).status, 405);
  assert.equal((await app.request("/api/github/webhook")).status, 405);
  assert.equal((await app.request("/api/probe/vote")).status, 405);
  assert.equal((await app.request("/", { method: "POST" })).status, 405);
});

test("the home page still renders when the database is unavailable", async () => {
  const app = createApp();
  app.db.raw.exec("DROP TABLE demand_votes");
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(await response.text(), /What should come next\?/);
});

test("commands wrap at slashes, never inside a flag, and copy as written", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes('data-copy-text="npx skills add 0xBreadguy/velvet --skill velvet-setup"'), "the copied text is the plain command");
  assert.ok(html.includes('<span class="nowrap">--skill</span>'), "a flag cannot be split across lines");
  assert.ok(html.includes('https://<wbr>github.com/<wbr>0xBreadguy/<wbr>velvet.git'), "a URL may wrap after a slash");
  assert.ok(!html.includes("/<wbr>/"), "never between the slashes of a scheme");
  // Stripping the wrap hints gives back exactly the command text.
  const block = /<pre id="cmd-agent"[^>]*><code>([\s\S]*?)<\/code><\/pre>/.exec(html)?.[1] ?? "";
  assert.equal(block.replace(/<[^>]+>/g, ""), "npx skills add 0xBreadguy/velvet --skill velvet-setup");
});
