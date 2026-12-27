import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import vm from "node:vm";
import { PROVIDER_PACK_URL } from "../src/env.ts";
import { createApp, bodyOf } from "./helpers.ts";

const APK = "https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk";

test("GET / renders the showcase with the headline, install tabs, and real captures", async () => {
  const app = createApp();
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(response.headers.get("Content-Type") ?? "", /^text\/html; charset=utf-8/);
  const html = await response.text();
  assert.match(html, /Pick a movie\. <span class="hero-line">Press OK\.<\/span>/);
  assert.match(html, /role="tablist" aria-label="Install method"/);
  assert.equal(html.match(/role="tab" /g)?.length, 4);
  assert.equal(html.match(/role="tabpanel"/g)?.length, 4);
  for (const id of ["agent", "docker", "binary", "tv"]) {
    assert.match(html, new RegExp(`id="tab-${id}" aria-controls="install-${id}"`));
    assert.match(html, new RegExp(`id="install-${id}" aria-labelledby="tab-${id}"`));
  }
  assert.ok(html.includes("npx skills add getvelvet/velvet --skill velvet-setup -y"));
  assert.ok(html.includes('<a href="/SKILL.md">Read the playbook it follows</a>'));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/skills/velvet-setup/SKILL.md"));
  assert.ok(html.includes('<a href="/PROFILE.md"><code>velvet-profile</code></a>'));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/skills/velvet-profile/SKILL.md"));
  assert.ok(html.includes("docker compose up -d"));
  assert.ok(html.includes("curl -fsSL https://getvelvet.tv/install.sh | bash"));
  assert.ok(html.includes("getvelvet.tv/apk"));
  assert.ok(html.includes("adb install -r velvet-tv.apk"));
  assert.ok(html.includes("/assets/screens/remote-ochre.webp"), "the companion phone is the real Warm Ochre remote capture");
  for (const film of ["dune-part-two", "in-the-mood-for-love", "arrival", "fantastic-mr-fox", "the-matrix", "chernobyl"]) {
    assert.ok(html.includes(`/assets/media/posters/${film}.webp`) && html.includes(`/assets/media/backdrops/${film}.webp`), `${film} poster and backdrop`);
  }
  assert.ok(html.includes("https://github.com/sponsors/0xBreadguy"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/LICENSE"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/docs/legal/TRADEMARK.md"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/.github/SECURITY.md"));
  assert.ok(html.includes('href="/cla"'));
  assert.equal(app.github.calls.length, 0, "the home page makes no outbound request");
});

test("GET / V1 Preview renders hardware-truth proof, phone Watch Here, and LG webOS preview", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes("Optical native") && html.includes("Heavy for optical") && html.includes("Audio unverified"));
  assert.ok(html.includes("Release Radar") && html.includes("Household profiles"));
  assert.ok(html.includes("Late-night audio") && html.includes("built-in subtitles"));
  assert.ok(html.includes("Direct play only") && html.includes("-c:v copy") && html.includes("won’t transcode it on the fly"));
  assert.ok(!html.includes("Night mix"), "use the plain-English Web Remote label Late-night audio");
  assert.ok(!/transcoding|OKLCH|Sandboxed Wasm/i.test(html), "keep builder jargon out of consumer homepage copy");
  assert.ok(!/<video\b|\.mp4/.test(html), "the stage is live markup: no video to download or autoplay");
  assert.ok(html.includes('src="/assets/felt.js?v=16" defer'));
  assert.ok(html.includes('src="/assets/showcase.js?v=16" defer'));
  assert.ok(html.includes("bash scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv &lt;tv-ip&gt;"), "works on a fresh clone, with no Wasm build");
  assert.ok(html.includes("https://github.com/getvelvet/velvet/releases/latest/download/velvet-webos.ipk"));
  assert.ok(html.includes("irm https://getvelvet.tv/install.ps1 | iex"));
  assert.ok(html.includes('href="/install.ps1"'));
  assert.ok(html.includes("Linux, macOS, and Windows"));
});

test("brand rule: pages carry the Velvet v3 lockup in navigation and Notched Swatch favicon", async () => {
  const app = createApp();
  for (const path of ["/", "/away", "/cla", "/missing"]) {
    const html = await (await app.request(path)).text();
    assert.equal(html.match(/class="brand-lockup"/g)?.length, 1, `${path} shows the inline Velvet v3 lockup once`);
    assert.ok(html.includes("wordmark-swatch-against") && html.includes("wordmark-swatch-sheen"), `${path} carries dyeable Notched Swatch paths`);
    assert.ok(!html.includes("velvet-mark-"), `${path} does not hot-link retired mark image`);
    assert.ok(html.includes('rel="icon" href="/assets/brand/velvet-favicon-32.svg"'), `${path} uses the Notched Swatch favicon`);
  }
});

test("HTML responses carry a strict content security policy and no inline script or style", async () => {
  const app = createApp();
  for (const path of ["/", "/away", "/cla", "/nope"]) {
    const response = await app.request(path);
    const csp = response.headers.get("Content-Security-Policy") ?? "";
    assert.match(csp, /default-src 'none'/);
    assert.match(csp, /frame-ancestors 'none'/);
    assert.match(csp, /media-src 'self'/);
    assert.match(csp, /script-src 'self' https:\/\/challenges\.cloudflare\.com/);
    assert.ok(!csp.includes("unsafe-inline"));
    assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
    const html = await response.text();
    assert.ok(!/<script(?![^>]*\bsrc=)/.test(html), `${path}: every script tag is external`);
    assert.ok(!/<style\b/i.test(html), `${path}: no inline style block`);
    assert.ok(!/\sstyle="/.test(html), `${path}: no inline style attributes`);
  }
});

test("the Downloader code shows Coming soon until DOWNLOADER_CODE is a valid code", async () => {
  assert.match(await (await createApp().request("/")).text(), /<dd class="code-pending" id="downloader-code">Coming soon<\/dd>/);
  assert.match(await (await createApp({ DOWNLOADER_CODE: "482913" }).request("/")).text(), /<dd class="code-digits" id="downloader-code">482 913<\/dd>/);
  assert.match(await (await createApp({ DOWNLOADER_CODE: "3545682" }).request("/")).text(), /<dd class="code-digits" id="downloader-code">354 5682<\/dd>/);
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
  assert.ok(script.includes("https://github.com/getvelvet/velvet/releases/latest/download"));
  for (const target of ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin"]) assert.ok(script.includes(target));
  assert.ok(script.includes("sha256sum -c -") && script.includes("shasum -a 256 -c -"));
  for (const step of ['"$HOME/.local/bin/velvet-brain" setup\n', "--non-interactive --json", `velvet-brain plugin install ${PROVIDER_PACK_URL}`, "https://getvelvet.tv/llms.txt", "docs/AGENT-SETUP.md"]) {
    assert.ok(script.includes(step), `missing next step: ${step}`);
  }
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`));
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bash_profile`));
  assert.ok(script.includes(`echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc`));
  assert.ok(script.indexOf("sha256sum -c -") < script.indexOf("tar xzf"), "the checksum is verified before unpacking");
  assert.ok(script.includes("brew install ffmpeg") && script.includes("TV direct-play works without it"));
  assert.ok(!script.includes("sudo "));
});

const unixOnly = process.platform === "win32" ? "POSIX shell installer tests run on Unix" : false;

test("the served /install.sh passes bash -n", { skip: unixOnly }, async () => {
  const script = await (await createApp().request("/install.sh")).text();
  const result = spawnSync("bash", ["-n"], { input: script, encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
});

// ---- Functional run of the served script against a local release fixture ---------------------

function sha256(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function fixture(platform = "Linux x86_64", opts: { brainScript?: string; pluginBody?: string; extraPlugin?: boolean; exampleBody?: string } = {}) {
  const root = mkdtempSync(join(tmpdir(), "velvet-install-"));
  const release = join(root, "release");
  const home = join(root, "home");
  const bin = join(root, "bin");
  const name = "velvet-brain-x86_64-unknown-linux-gnu";
  mkdirSync(join(release, name, "plugins"), { recursive: true });
  mkdirSync(home);
  mkdirSync(bin);
  writeFileSync(join(release, name, "velvet-brain"), opts.brainScript ?? "#!/bin/sh\necho fixture-brain\n");
  writeFileSync(join(release, name, "plugins", "tmdb.component.wasm"), opts.pluginBody ?? "wasm");
  if (opts.extraPlugin) writeFileSync(join(release, name, "plugins", "trakt.component.wasm"), "new");
  writeFileSync(join(release, name, "velvet.example.toml"), opts.exampleBody ?? "[brain]\n");
  assert.equal(spawnSync("tar", ["-C", release, "-czf", join(release, `${name}.tar.gz`), name]).status, 0);
  rmSync(join(release, name), { recursive: true });
  // A stand-in uname pins the platform so the test behaves the same on any host.
  writeFileSync(join(bin, "uname"), `#!/bin/sh\necho "${platform}"\n`);
  chmodSync(join(bin, "uname"), 0o755);
  writeFileSync(join(bin, "systemctl"), '#!/bin/sh\necho "$*" >> "$HOME/service.log"\n');
  chmodSync(join(bin, "systemctl"), 0o755);
  // Darwin's mktemp -d can ignore TMPDIR without an explicit template.
  writeFileSync(join(bin, "mktemp"), '#!/bin/sh\nexec /usr/bin/mktemp "$@" "$TMPDIR/velvet.XXXXXXXXXX"\n', { mode: 0o755 });
  const tarball = join(release, `${name}.tar.gz`);
  const writeSums = (hash: string) =>
    writeFileSync(join(release, "SHA256SUMS.txt"), `${"0".repeat(64)}  velvet-tv.apk\n${hash}  ${name}.tar.gz\n`);
  writeSums(sha256(tarball));
  const tmp = join(root, "tmp");
  mkdirSync(tmp);
  return { root, release, home, bin, tmp, writeSums, tarball };
}

/** Runs the served installer against the fixture. An `undefined` override removes that variable. */
async function runInstaller(fx: ReturnType<typeof fixture>, opts: { args?: string[]; env?: Record<string, string | undefined> } = {}) {
  const script = await (await createApp().request("/install.sh")).text();
  const env: Record<string, string | undefined> = {
    PATH: `${fx.bin}:${process.env.PATH}`,
    HOME: fx.home,
    TMPDIR: fx.tmp,
    VELVET_RELEASE_BASE: pathToFileURL(fx.release).href,
    VELVET_UNSAFE_ALLOW_FILE_MIRROR: "1",
    ...opts.env,
  };
  return spawnSync("bash", ["-s", "--", ...(opts.args ?? [])], {
    input: script,
    timeout: 10000,
    killSignal: "SIGKILL",
    encoding: "utf8",
    env: Object.fromEntries(Object.entries(env).filter(([, value]) => value !== undefined)) as Record<string, string>,
  });
}

/** Puts a fake curl on the fixture's PATH that logs its arguments and fails, so nothing goes out. */
function stubCurl(fx: ReturnType<typeof fixture>): () => string[] {
  const log = join(fx.root, "curl.log");
  writeFileSync(join(fx.bin, "curl"), `#!/bin/sh\necho "$*" >> "${log}"\nexit 7\n`);
  chmodSync(join(fx.bin, "curl"), 0o755);
  return () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : []);
}

test("install.sh installs the brain, symlink, and plugins when the checksum matches", { skip: unixOnly }, async () => {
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
    assert.ok(result.stdout.includes('Next steps:\n\n  "$HOME/.local/bin/velvet-brain" setup\n'), "the one setup command leads, and works before a PATH reload");
    assert.ok(result.stdout.includes("--non-interactive --json"));
    assert.ok(result.stdout.includes(`velvet-brain plugin install ${PROVIDER_PACK_URL}`));
    assert.ok(result.stdout.includes("https://getvelvet.tv/llms.txt"));
    assert.match(result.stderr, /warning: installing from a local file mirror/);
    assert.deepEqual(readdirSync(fx.tmp), [], "the download directory is removed on exit");
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("install.sh refuses to unpack on a checksum mismatch or a missing checksum entry", { skip: unixOnly }, async () => {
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

test("install.sh stops on a platform without a prebuilt binary", { skip: unixOnly }, async () => {
  const fx = fixture("FreeBSD amd64");
  try {
    const result = await runInstaller(fx);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /no prebuilt binary for FreeBSD amd64/);
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("install.sh trims trailing slashes on VELVET_RELEASE_BASE", { skip: unixOnly }, async () => {
  const fx = fixture();
  try {
    const ok = await runInstaller(fx, { env: { VELVET_RELEASE_BASE: `${pathToFileURL(fx.release).href}///` } });
    assert.equal(ok.status, 0, ok.stderr);
    assert.ok(existsSync(join(fx.home, ".local/bin/velvet-brain")));
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("install.sh refuses any mirror that is not https, and file:// without the explicit test opt-in", { skip: unixOnly }, async () => {
  for (const [base, allow] of [
    ["file", undefined],
    ["file", "0"],
    ["file", "true"],
    ["http://127.0.0.1:1/velvet", "1"],
    ["ftp://127.0.0.1/velvet", "1"],
    ["127.0.0.1/velvet", "1"],
    ["-o/etc/passwd", "1"],
  ] as const) {
    const fx = fixture();
    try {
      const curlCalls = stubCurl(fx);
      const result = await runInstaller(fx, {
        env: { VELVET_RELEASE_BASE: base === "file" ? pathToFileURL(fx.release).href : base, VELVET_UNSAFE_ALLOW_FILE_MIRROR: allow },
      });
      assert.equal(result.status, 1, `${base} ${allow}: ${result.stderr}`);
      assert.match(result.stderr, /refusing .*Nothing was installed/);
      assert.deepEqual(curlCalls(), [], `${base}: refused before any download`);
      assert.ok(!existsSync(join(fx.home, ".local")), `${base}: nothing may be installed`);
    } finally {
      rmSync(fx.root, { recursive: true, force: true });
    }
  }
});

test("install.sh downloads over HTTPS only, with timeouts and retries", { skip: unixOnly }, async () => {
  for (const base of [undefined, "https://mirror.invalid/velvet"]) {
    const fx = fixture();
    try {
      const curlCalls = stubCurl(fx);
      // The file opt-in must not loosen a real download.
      const result = await runInstaller(fx, { env: { VELVET_RELEASE_BASE: base } });
      assert.notEqual(result.status, 0);
      const [first, ...rest] = curlCalls();
      assert.deepEqual(rest, [], "a failed download stops the install");
      const source = base ?? "https://github.com/getvelvet/velvet/releases/latest/download";
      assert.equal(
        first,
        `-fsSL --proto =https --proto-redir =https --connect-timeout 15 --max-time 300 --retry 3 --globoff -o velvet-brain-x86_64-unknown-linux-gnu.tar.gz -- ${source}/velvet-brain-x86_64-unknown-linux-gnu.tar.gz`,
      );
      assert.deepEqual(readdirSync(fx.tmp), [], "the download directory is removed on failure");
    } finally {
      rmSync(fx.root, { recursive: true, force: true });
    }
  }
});

test("install.sh fails fast, before downloading, when HOME is missing or an argument is unknown", { skip: unixOnly }, async () => {
  const fx = fixture();
  try {
    const curlCalls = stubCurl(fx);
    for (const home of [undefined, "", "relative/home"]) {
      const result = await runInstaller(fx, { env: { HOME: home } });
      assert.equal(result.status, 1, `HOME=${home}`);
      assert.match(result.stderr, /HOME must be set/);
    }
    for (const args of [["--yes"], ["v0.1.0"], ["--help-me"], [""], ["--dir=%s"]]) {
      const result = await runInstaller(fx, { args });
      assert.equal(result.status, 2, args.join(" "));
      assert.ok(result.stderr.includes(`unknown argument: ${args[0]} (try --help)`), result.stderr);
    }
    for (const flag of ["-h", "--help"]) {
      const result = await runInstaller(fx, { args: [flag], env: { HOME: undefined } });
      assert.equal(result.status, 0, result.stderr);
      assert.match(result.stdout, /^Usage:$/m);
      assert.equal(result.stderr, "");
    }
    assert.deepEqual(curlCalls(), []);
    assert.deepEqual(readdirSync(fx.home), []);
    assert.deepEqual(readdirSync(fx.tmp), []);
  } finally {
    rmSync(fx.root, { recursive: true, force: true });
  }
});

test("install.sh validates staged --version before replacing live files and rolls back mid-swap failures", { skip: unixOnly }, async () => {
  const v1 = fixture("Linux x86_64", {
    brainScript: "#!/bin/sh\necho velvet-v1\n",
    pluginBody: "wasm-v1",
    exampleBody: "[brain]\nversion = 1\n",
  });
  const badV2 = fixture("Linux x86_64", {
    brainScript: "#!/bin/sh\nexit 1\n",
    pluginBody: "wasm-v2-bad",
    exampleBody: "[brain]\nversion = 2\n",
  });
  const goodV2 = fixture("Linux x86_64", {
    brainScript: "#!/bin/sh\necho velvet-v2\n",
    pluginBody: "wasm-v2",
    exampleBody: "[brain]\nversion = 2\n",
  });
  try {
    // 1. Install working v1.
    const res1 = await runInstaller(v1);
    assert.equal(res1.status, 0, res1.stderr);
    const liveBin = join(v1.home, ".local/bin/velvet-brain");
    const liveLink = join(v1.home, ".local/bin/velvet");
    const livePlugin = join(v1.home, ".local/share/velvet/plugins/tmdb.component.wasm");
    const liveExample = join(v1.home, ".local/share/velvet/velvet.example.toml");
    assert.equal(readFileSync(liveBin, "utf8"), "#!/bin/sh\necho velvet-v1\n");
    assert.equal(readFileSync(livePlugin, "utf8"), "wasm-v1");

    // 2. Attempt upgrade to a binary that fails --version -> live v1 stays untouched.
    const resBad = await runInstaller(v1, { env: { VELVET_RELEASE_BASE: pathToFileURL(badV2.release).href } });
    assert.equal(resBad.status, 1);
    assert.match(resBad.stderr, /failed its --version check\. Nothing was installed/);
    assert.equal(readFileSync(liveBin, "utf8"), "#!/bin/sh\necho velvet-v1\n");
    assert.equal(readFileSync(livePlugin, "utf8"), "wasm-v1");
    assert.equal(readFileSync(liveExample, "utf8"), "[brain]\nversion = 1\n");

    // 3. Inject a mid-swap failure after binary + symlink have been moved -> rollback restores v1.
    const realMv = spawnSync("which", ["mv"], { encoding: "utf8" }).stdout.trim();
    const counterFile = join(v1.root, "mv-count");
    writeFileSync(counterFile, "0");
    writeFileSync(
      join(v1.bin, "mv"),
      `#!/bin/sh\ncount=$(cat "${counterFile}")\ncount=$((count + 1))\necho "$count" > "${counterFile}"\nif [ "$count" -eq 3 ]; then echo "simulated mv failure" >&2; exit 1; fi\nexec "${realMv}" "$@"\n`,
    );
    chmodSync(join(v1.bin, "mv"), 0o755);

    const resFail = await runInstaller(v1, { env: { VELVET_RELEASE_BASE: pathToFileURL(goodV2.release).href } });
    assert.equal(resFail.status, 1);
    assert.match(resFail.stderr, /restoring previous installation/);
    assert.equal(readFileSync(liveBin, "utf8"), "#!/bin/sh\necho velvet-v1\n");
    assert.equal(lstatSync(liveBin).mode & 0o777, 0o755);
    assert.equal(readlinkSync(liveLink), "velvet-brain");
    assert.equal(readFileSync(livePlugin, "utf8"), "wasm-v1");
    assert.equal(readFileSync(liveExample, "utf8"), "[brain]\nversion = 1\n");
    assert.deepEqual(
      readdirSync(join(v1.home, ".local/bin")).filter((f) => f.includes(".velvet-new.")),
      [],
      "no staged temp files left behind in bin",
    );
    assert.deepEqual(
      readdirSync(join(v1.home, ".local/share/velvet/plugins")).filter((f) => f.includes(".velvet-new.")),
      [],
      "no staged temp files left behind in plugins",
    );
  } finally {
    rmSync(v1.root, { recursive: true, force: true });
    rmSync(badV2.root, { recursive: true, force: true });
    rmSync(goodV2.root, { recursive: true, force: true });
  }
});

for (const scenario of ["upgrade", "first install", "final rename", "restore failure"]) {
  test(`install.sh handles TERM during ${scenario}`, { skip: unixOnly }, async (t) => {
    const fx = fixture();
    const v2 = fixture(undefined, { brainScript: "#!/bin/sh\necho v2\n", pluginBody: "v2", extraPlugin: true, exampleBody: "v2" });
    t.after(() => {
      for (const f of [fx, v2]) rmSync(f.root, { recursive: true, force: true });
    });
    const first = scenario === "first install";
    const bin = join(fx.home, ".local/bin");
    const share = join(fx.home, ".local/share/velvet");
    const services = join(fx.home, "service.log");
    if (!first) {
      const installed = await runInstaller(fx);
      assert.equal(installed.status, 0, installed.stderr);
      assert.match(installed.stdout, /existing systemd service/);
      rmSync(services);
      // A distinct, working link makes a missed restore observable.
      rmSync(join(bin, "velvet"));
      symlinkSync("./velvet-brain", join(bin, "velvet"));
      writeFileSync(join(share, "plugins/custom.component.wasm"), "custom");
    }
    const failRestore = scenario === "restore failure";
    writeFileSync(join(fx.bin, "mv"), `#!/bin/sh
count=$(cat "$HOME/count" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "$HOME/count"
if [ "$count" -eq ${scenario === "final rename" ? 5 : 3} ]; then
  ${scenario === "final rename" ? '/bin/mv "$@" || exit 1' : ""}
  kill -TERM "$PPID"
  exit 0
fi
${failRestore ? 'if [ "$count" -gt 3 ]; then kill -TERM "$PPID"; exit 1; fi' : ""}
exec /bin/mv "$@"
`, { mode: 0o755 });
    const result = await runInstaller(fx, { env: { VELVET_RELEASE_BASE: pathToFileURL(v2.release).href } });
    assert.equal(result.status, 143, result.stderr);
    assert.doesNotMatch(result.stdout, /installed velvet-brain|service restart/);
    assert.equal(existsSync(services), false);
    if (failRestore) {
      assert.equal(readFileSync(join(fx.home, "count"), "utf8"), "6\n");
      const [dir] = readdirSync(fx.tmp, { withFileTypes: true });
      assert.ok(dir && dir.isDirectory(), `Expected a recovery directory in ${fx.tmp}. Installer stderr:\n${result.stderr}`);
      const recovery = join(fx.tmp, dir.name);
      assert.ok(result.stderr.includes(recovery), result.stderr);
      assert.match(readFileSync(join(recovery, "backup/1"), "utf8"), /fixture-brain/);
      assert.match(readFileSync(join(recovery, "swapped"), "utf8"), /velvet-brain/);
      return;
    }
    assert.deepEqual(readdirSync(fx.tmp), []);
    assert.deepEqual(readdirSync(bin).sort(), first ? [] : ["velvet", "velvet-brain"]);
    assert.deepEqual(readdirSync(share).sort(), first ? ["plugins"] : ["plugins", "velvet.example.toml"]);
    assert.deepEqual(readdirSync(join(share, "plugins")).sort(), first ? [] : ["custom.component.wasm", "tmdb.component.wasm"]);
    if (!first) {
      assert.equal(readlinkSync(join(bin, "velvet")), "./velvet-brain");
      assert.equal(spawnSync(join(bin, "velvet"), { encoding: "utf8" }).stdout, "fixture-brain\n");
      assert.equal(readFileSync(join(share, "plugins/tmdb.component.wasm"), "utf8"), "wasm");
      assert.equal(readFileSync(join(share, "velvet.example.toml"), "utf8"), "[brain]\n");
    }
  });
}

// ---- Windows PowerShell installer (/install.ps1) ---------------------------------------------

test("GET /install.ps1 serves a PowerShell script with the documented headers and security invariants", async () => {
  const app = createApp();
  const response = await app.request("/install.ps1");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("Content-Type"), "text/plain; charset=utf-8");
  assert.equal(response.headers.get("Cache-Control"), "public, max-age=300");
  assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
  const script = await response.text();
  assert.ok(script.startsWith("# Velvet brain installer for Windows.\n"));
  assert.match(script, /^[\x0A\x20-\x7E]*$/, "ASCII only so Windows PowerShell 5.1 cannot mis-decode it");
  assert.ok(script.includes("https://github.com/getvelvet/velvet/releases/latest/download"));
  assert.ok(script.includes("x86_64-pc-windows-msvc"));
  assert.ok(script.includes("$req.AllowAutoRedirect = $false"), "disables automatic redirects to block PS 5.1 HTTPS->HTTP downgrade");
  assert.ok(script.includes("$req.Timeout = 300000"), "bounds download timeout");
  assert.ok(script.includes("refusing non-HTTPS redirect"), "validates redirect targets stay HTTPS");
  assert.ok(script.includes("Tls12"));
  assert.ok(script.indexOf("Get-FileHash") < script.indexOf("ZipFile]::OpenRead"), "SHA-256 verified before reading zip");
  assert.ok(script.indexOf("ZipFile]::OpenRead") < script.indexOf("Expand-Archive"), "Zip Slip preflight runs before Expand-Archive");
  assert.ok(script.indexOf("Expand-Archive") < script.indexOf("--version"), "staged binary --version preflight runs after unpack");
  assert.ok(
    script.indexOf("--version") < script.indexOf("New-Item -ItemType Directory -Force"),
    "no install directory is created before staged binary preflight",
  );
  assert.ok(
    script.indexOf("foreach ($plugin in $stagedPlugins)") < script.indexOf("Remove-Item -LiteralPath $entry.Backup"),
    "backups are retained until plugin swaps succeed",
  );
  assert.ok(script.includes("$backups.Count - 1"), "rollback restores swapped files in reverse order");
  assert.ok(script.indexOf("$baseUri.IsFile") < script.indexOf("New-Item -ItemType Directory -Path $tmp"), "the mirror is checked before anything is written");
  assert.ok(script.includes("$env:VELVET_UNSAFE_ALLOW_FILE_MIRROR -ne '1'"));
  assert.ok(script.includes(String.raw`schtasks.exe /Query /TN '\Velvet\VelvetBrain'`), "an existing background task is detected");
  for (const step of ["Next steps:\n\n  velvet-brain setup\n", "velvet-brain setup --non-interactive --json", `velvet-brain plugin install ${PROVIDER_PACK_URL}`, "https://getvelvet.tv/llms.txt", "velvet-brain service restart"]) {
    assert.ok(script.includes(step), `missing next step: ${step}`);
  }
  assert.ok(script.includes("winget install Gyan.FFmpeg"));
  for (const banned of ["RunAs", "setx", "SKIP_VERIFY", "Set-ExecutionPolicy"]) {
    assert.ok(!script.includes(banned), `script must not contain ${banned}`);
  }
  assert.ok(!/^\s*exit\b/m.test(script), "exit would close the terminal under irm ... | iex");
  assert.equal((await app.request("/install.ps1", { method: "HEAD" })).status, 200);
  assert.equal((await app.request("/install.ps1", { method: "POST" })).status, 405);
});

const psCandidates = process.env.VELVET_PS_ENGINE ? [process.env.VELVET_PS_ENGINE] : ["pwsh", "powershell"];
const psEngine = psCandidates.find((bin) => spawnSync(bin, ["-NoProfile", "-Command", "exit 0"]).status === 0);
const psSkip = psEngine ? false : "no PowerShell engine (pwsh/powershell) available on this host";

test("the served /install.ps1 parses with zero PowerShell syntax errors", { skip: psSkip }, async () => {
  const root = mkdtempSync(join(tmpdir(), "velvet-ps1-parse-"));
  try {
    const scriptPath = join(root, "install.ps1");
    writeFileSync(scriptPath, await (await createApp().request("/install.ps1")).text(), "utf8");
    const cmd = [
      "$errs = $null",
      "[void][System.Management.Automation.Language.Parser]::ParseFile($env:VELVET_SCRIPT, [ref]$null, [ref]$errs)",
      "if ($errs.Count -gt 0) { $errs | ForEach-Object { [Console]::Error.WriteLine($_.Message) }; exit 1 }",
    ].join("; ");
    const result = spawnSync(psEngine!, ["-NoProfile", "-NonInteractive", "-Command", cmd], {
      encoding: "utf8",
      env: { ...process.env, VELVET_SCRIPT: scriptPath },
    });
    assert.equal(result.status, 0, result.stderr);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

function windowsTestBinary(): Buffer {
  if (process.platform !== "win32") return Buffer.from("fake-pe-brain");
  for (const candidate of ["C:\\Windows\\System32\\tar.exe", "C:\\Windows\\System32\\curl.exe", process.execPath]) {
    if (existsSync(candidate)) return readFileSync(candidate);
  }
  return readFileSync(process.execPath);
}

function psFixture(engine: string, opts: { brainBytes?: Buffer; pluginBody?: string } = {}) {
  const root = mkdtempSync(join(tmpdir(), "velvet-ps1-fx-"));
  const release = join(root, "release");
  const localAppData = join(root, "local");
  const appData = join(root, "roaming");
  const tmp = join(root, "tmp");
  const pkgName = "velvet-brain-x86_64-pc-windows-msvc";
  const stage = join(release, pkgName);
  mkdirSync(join(stage, "plugins"), { recursive: true });
  mkdirSync(localAppData, { recursive: true });
  mkdirSync(appData, { recursive: true });
  mkdirSync(tmp, { recursive: true });
  writeFileSync(join(stage, "velvet-brain.exe"), opts.brainBytes ?? windowsTestBinary());
  writeFileSync(join(stage, "velvet-brainw.exe"), "fake-pe-brainw");
  writeFileSync(join(stage, "plugins", "tmdb.component.wasm"), opts.pluginBody ?? "wasm");
  writeFileSync(join(stage, "velvet.example.toml"), "[brain]\n");
  const zipPath = join(release, `${pkgName}.zip`);
  const zipRes = spawnSync(
    engine,
    ["-NoProfile", "-NonInteractive", "-Command", "Compress-Archive -Path $env:SRC -DestinationPath $env:DST -Force"],
    { encoding: "utf8", env: { ...process.env, SRC: stage, DST: zipPath } },
  );
  assert.equal(zipRes.status, 0, zipRes.stderr);
  rmSync(stage, { recursive: true, force: true });
  const writeSums = (hash: string) =>
    writeFileSync(join(release, "SHA256SUMS.txt"), `${"0".repeat(64)}  velvet-tv.apk\n${hash}  ${pkgName}.zip\n`);
  writeSums(sha256(zipPath));
  return { root, release, localAppData, appData, tmp, zipPath, writeSums, pkgName };
}

test("install.ps1 installs verified Windows binaries and refuses tampered downloads", { skip: psSkip }, async () => {
  const engine = psEngine!;
  const script = await (await createApp().request("/install.ps1")).text();

  // Save/restore HKCU\Environment\Path (existence, raw value, and RegistryValueKind) on Windows.
  const readUserPath = (): { exists: boolean; value: string; kind: string } | null => {
    if (process.platform !== "win32") return null;
    const res = spawnSync(
      engine,
      [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$false); try { $v=$k.GetValue('Path',$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames); if ($null -eq $v) { '{\"exists\":false,\"value\":\"\",\"kind\":\"ExpandString\"}' } else { @{exists=$true;value=[string]$v;kind=$k.GetValueKind('Path').ToString()} | ConvertTo-Json -Compress } } finally { $k.Close() }",
      ],
      { encoding: "utf8" },
    );
    return res.status === 0 ? (JSON.parse(res.stdout.trim()) as { exists: boolean; value: string; kind: string }) : null;
  };
  const savedUserPath = readUserPath();

  const runPs = (fx: ReturnType<typeof psFixture>, arch = "AMD64", extra: Record<string, string | undefined> = {}) => {
    const scriptPath = join(fx.root, "install.ps1");
    writeFileSync(scriptPath, script, "utf8");
    const overrides: Record<string, string | undefined> = {
      OS: "Windows_NT",
      PROCESSOR_ARCHITECTURE: arch,
      PROCESSOR_ARCHITEW6432: undefined,
      LOCALAPPDATA: fx.localAppData,
      APPDATA: fx.appData,
      TEMP: fx.tmp,
      TMP: fx.tmp,
      TMPDIR: fx.tmp,
      VELVET_RELEASE_BASE: pathToFileURL(fx.release).href,
      VELVET_UNSAFE_ALLOW_FILE_MIRROR: "1",
      ...extra,
    };
    const overrideKeys = new Set(Object.keys(overrides).map((k) => k.toUpperCase()));
    const env: Record<string, string> = {};
    for (const [k, v] of Object.entries(process.env)) {
      if (v !== undefined && !overrideKeys.has(k.toUpperCase())) env[k] = v;
    }
    for (const [k, v] of Object.entries(overrides)) {
      if (v !== undefined) env[k] = v;
    }
    return spawnSync(engine, ["-NoProfile", "-NonInteractive", "-File", scriptPath], {
      encoding: "utf8",
      env,
    });
  };

  try {
    // 1. Happy path
    const okFx = psFixture(engine);
    try {
      const res = runPs(okFx);
      assert.equal(res.status, 0, res.stderr + res.stdout);
      assert.ok(existsSync(join(okFx.localAppData, "Velvet", "bin", "velvet-brain.exe")));
      assert.ok(existsSync(join(okFx.localAppData, "Velvet", "bin", "velvet-brainw.exe")));
      assert.ok(existsSync(join(okFx.localAppData, "Velvet", "bin", "velvet.exe")));
      assert.ok(existsSync(join(okFx.localAppData, "Velvet", "plugins", "tmdb.component.wasm")));
      assert.ok(existsSync(join(okFx.localAppData, "Velvet", "velvet.example.toml")));
      assert.match(res.stdout, /checksum verified/);
      assert.match(res.stdout, /Next steps:\s+velvet-brain setup\s/);
      assert.deepEqual(readdirSync(okFx.tmp), [], "temp download directory removed on exit");
    } finally {
      rmSync(okFx.root, { recursive: true, force: true });
    }

    // 2. Tamper cases: mismatch, missing entry, altered zip
    for (const tamper of ["mismatch", "missing", "altered-zip"] as const) {
      const badFx = psFixture(engine);
      try {
        if (tamper === "mismatch") badFx.writeSums("f".repeat(64));
        if (tamper === "missing") writeFileSync(join(badFx.release, "SHA256SUMS.txt"), `${"0".repeat(64)}  velvet-tv.apk\n`);
        if (tamper === "altered-zip") writeFileSync(badFx.zipPath, Buffer.concat([readFileSync(badFx.zipPath), Buffer.from("x")]));
        const res = runPs(badFx);
        assert.notEqual(res.status, 0, `${tamper} must fail`);
        assert.match(res.stderr + res.stdout, /Nothing was installed/);
        assert.ok(!existsSync(join(badFx.localAppData, "Velvet")), `${tamper}: nothing may be installed`);
        assert.deepEqual(readdirSync(badFx.tmp), [], `${tamper}: temp dir cleaned up`);
      } finally {
        rmSync(badFx.root, { recursive: true, force: true });
      }
    }

    // 3. Unsupported architecture (ARM64)
    const armFx = psFixture(engine);
    try {
      const res = runPs(armFx, "ARM64");
      assert.notEqual(res.status, 0);
      assert.match(res.stderr + res.stdout, /no prebuilt binary for Windows ARM64/);
    } finally {
      rmSync(armFx.root, { recursive: true, force: true });
    }

    // 4. Non-HTTPS mirrors, including file:// without the explicit test opt-in
    const mirrorFx = psFixture(engine);
    try {
      for (const extra of [
        { VELVET_UNSAFE_ALLOW_FILE_MIRROR: undefined },
        { VELVET_UNSAFE_ALLOW_FILE_MIRROR: "true" },
        { VELVET_RELEASE_BASE: "http://127.0.0.1:1/velvet" },
        { VELVET_RELEASE_BASE: "not a url" },
      ]) {
        const res = runPs(mirrorFx, "AMD64", extra);
        assert.notEqual(res.status, 0, JSON.stringify(extra));
        assert.match(res.stderr + res.stdout, /refusing a file:\/\/|refusing non-HTTPS|not a valid URL/);
        assert.ok(!existsSync(join(mirrorFx.localAppData, "Velvet")), "nothing may be installed");
        assert.deepEqual(readdirSync(mirrorFx.tmp), [], "nothing is downloaded");
      }
    } finally {
      rmSync(mirrorFx.root, { recursive: true, force: true });
    }

    // 5. Staged --version preflight failure leaves existing Windows installation untouched
    if (process.platform === "win32") {
      const badBinFx = psFixture(engine, { brainBytes: Buffer.from("not-a-valid-pe-binary"), pluginBody: "wasm-bad" });
      try {
        const res = runPs(badBinFx);
        assert.notEqual(res.status, 0, "invalid binary must fail --version preflight");
        assert.match(res.stderr + res.stdout, /failed its --version check\. Nothing was installed/);
        assert.ok(!existsSync(join(badBinFx.localAppData, "Velvet")), "nothing may be installed when --version fails");
      } finally {
        rmSync(badBinFx.root, { recursive: true, force: true });
      }
    }
  } finally {
    if (process.platform === "win32" && savedUserPath !== null) {
      spawnSync(
        engine,
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          savedUserPath.exists
            ? "$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$true); try { $k.SetValue('Path',$env:VELVET_RESTORE_PATH,[Enum]::Parse([Microsoft.Win32.RegistryValueKind],$env:VELVET_RESTORE_KIND)) } finally { $k.Close() }"
            : "$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$true); try { $k.DeleteValue('Path',$false) } finally { $k.Close() }",
        ],
        { env: { ...process.env, VELVET_RESTORE_PATH: savedUserPath.value, VELVET_RESTORE_KIND: savedUserPath.kind } },
      );
    }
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

test("the home page renders without touching the database", async () => {
  const app = createApp();
  app.db.raw.exec("DROP TABLE demand_votes");
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(await response.text(), /Install Velvet/);
});

test("every page is set up for phones: zoom stays on, digits are not turned into phone links", async () => {
  const app = createApp();
  for (const path of ["/", "/for", "/for/plex", "/away", "/cla", "/nope"]) {
    const html = await (await app.request(path)).text();
    const viewport = /<meta name="viewport" content="([^"]*)">/.exec(html)?.[1] ?? "";
    assert.match(viewport, /width=device-width/, `${path} sizes to the device`);
    assert.match(viewport, /viewport-fit=cover/, `${path} can pad around a notch`);
    assert.ok(!/user-scalable|maximum-scale|minimum-scale/.test(viewport), `${path} never blocks pinch zoom`);
    // Without this, iOS can turn the Downloader code into a tappable phone number.
    assert.match(html, /<meta name="format-detection" content="telephone=no/, `${path} opts out of number detection`);
  }
});

test("commands wrap at slashes, never inside a flag, and copy as written", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes('data-copy-text="npx skills add getvelvet/velvet --skill velvet-setup -y"'), "the copied text is the plain command");
  assert.ok(html.includes('<span class="nowrap">--skill</span>'), "a flag cannot be split across lines");
  assert.ok(html.includes('https://<wbr>github.com/<wbr>getvelvet/<wbr>velvet.git'), "a URL may wrap after a slash");
  assert.ok(!html.includes("/<wbr>/"), "never between the slashes of a scheme");
  // Stripping the wrap hints gives back exactly the command text.
  const block = /<pre id="cmd-agent"[^>]*><code>([\s\S]*?)<\/code><\/pre>/.exec(html)?.[1] ?? "";
  assert.equal(block.replace(/<[^>]+>/g, ""), "npx skills add getvelvet/velvet --skill velvet-setup -y");
});

test("GET / is three bands: the hero stage, why switch, and Install, closed by a slim felt edge", async () => {
  const html = await (await createApp().request("/")).text();
  const order = ['id="hero-title"', 'id="tour-stage"', 'id="switch"', 'id="install"', 'class="install-head install-felt"'].map((needle) => html.indexOf(needle));
  for (let i = 0; i < order.length; i += 1) {
    assert.ok(order[i]! > 0, `found band marker ${i}`);
    if (i > 0) assert.ok(order[i - 1]! < order[i]!, `band ${i - 1} precedes band ${i}`);
  }
  assert.equal(html.match(/<section /g)?.length, 3, "three bands, and no more");
  assert.ok(!html.includes("data-felt-band"), "the felt signature is an edge, not a band");
  assert.ok(html.includes('href="/away"'));
  for (const slug of ["stremio", "debrid", "jellyfin", "plex", "kodi", "local-libraries"]) {
    assert.ok(html.includes(`id="from-${slug}"`) && html.includes(`data-from="${slug}"`), `why-switch covers ${slug}`);
    assert.ok(html.includes(`href="/for/${slug}"`), `why-switch links the ${slug} guide`);
  }
});

test("the hero stage server-renders every chapter in its finished state", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(
    html.includes('data-stage data-chapter="wall" data-wall="wall" data-pick="plays" data-osd="on" data-handoff="tv"'),
    "without JS the stage shows the merged wall, the film already playing, lifted captions, and the film on the TV",
  );
  assert.equal(html.match(/data-poster=/g)?.length, 6, "six real posters on the wall");
  assert.equal(html.match(/data-chapter-tab=/g)?.length, 4, "four chapters");
  for (const id of ["wall", "pick", "picture", "handoff"]) assert.ok(html.includes(`data-chapter-tab="${id}"`), `chapter ${id}`);
  for (const control of ['data-set-wall="apps"', 'data-set-pick="skipped"', 'data-set-pick="plays"', 'data-set-osd="off"', 'data-set-handoff="phone"', "data-tour-toggle"]) {
    assert.ok(html.includes(control), `stage offers ${control}`);
  }
  assert.ok(html.includes("data-companion"), "the companion phone sits on the stage");
  assert.ok(html.includes("Dune.Part.Two") && html.includes("TrueHD"), "the messy release names are on the page, behind the switch");
  // Chapter two rests on the film playing: the list of files is what Velvet skipped, never a picker to use.
  assert.match(html, /data-set-pick="skipped" aria-pressed="false">What Velvet skipped</);
  assert.match(html, /data-set-pick="plays" aria-pressed="true">Just plays</);
  assert.ok(html.includes("No file picking") && html.includes("Press OK. It just plays."), "chapter two says the picker is gone");
  assert.equal(html.match(/class="skip-row/g)?.length, 6, "six files Velvet checked so nobody has to");
  assert.ok(html.includes("Choose Source is still one press away"), "manual choice is still there for anyone who wants it");
  assert.ok(!/data-set-room|data-pick-peek|pick-card/.test(html), "no source-picker modal rests on the stage");
});

test("GET /away renders zero-knowledge launcher and /connect, /travel, /remote 302 to /away", async () => {
  const app = createApp();
  const res = await app.request("/away");
  assert.equal(res.status, 200);
  const html = await res.text();
  assert.ok(html.includes("Reach Velvet away from home."));
  assert.ok(html.includes("http://100.101.102.103:7420/remote"));
  assert.ok(html.includes("http://&lt;tailscale-address&gt;:7420/remote"));
  assert.ok(html.includes("data-away-form novalidate hidden"), "form stays hidden without JS so GET cannot leak addresses");
  assert.ok(html.includes("Didn’t open?"));
  assert.ok(html.includes("On a hotel TV"));
  assert.ok(html.includes("Ask your home AI agent"));
  assert.ok(html.includes("HTTPS and a shorter address"));
  assert.ok(html.includes("What this page knows"));

  for (const alias of ["/connect", "/travel", "/remote"]) {
    const redir = await app.request(alias);
    assert.equal(redir.status, 302, `${alias} redirects`);
    assert.equal(redir.headers.get("Location"), "/away");
    assert.equal(redir.headers.get("Cache-Control"), "no-store");
  }
});

test("site.js parseAwayAddress enforces private/Tailscale allowlist and parseAwayHandoff validates fragments", () => {
  type AwayTestApi = {
    parseAwayAddress: (raw: string) => { ok: boolean; kind?: string; remoteUrl?: string; launchUrl?: string; note?: string; error?: string };
    parseAwayHandoff: (hash: string) => { name: string; away: string; home: string } | null;
  };
  const jsPath = join(fileURLToPath(new URL("../public/assets/site.js", import.meta.url)));
  const source = readFileSync(jsPath, "utf8");
  const box: { api: AwayTestApi | null } = { api: null };
  const fakeDoc = {
    documentElement: { classList: { add() {} }, setAttribute() {}, removeAttribute() {}, hasAttribute: () => false },
    addEventListener() {},
  };
  const win: Record<string, unknown> = {
    location: { pathname: "/away", search: "", hash: "", assign() {} },
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    sessionStorage: { getItem: () => null, setItem() {}, removeItem() {} },
    __VELVET_SITE_TEST__: (api: AwayTestApi) => {
      box.api = api;
    },
  };
  vm.runInNewContext(source, { window: win, document: fakeDoc, URL, URLSearchParams, Date });
  assert.ok(box.api, "site.js exported test helpers");
  const api = box.api;

  const ip = api.parseAwayAddress("100.64.10.20");
  assert.equal(ip.ok, true);
  assert.equal(ip.kind, "tailscale");
  assert.equal(ip.remoteUrl, "http://100.64.10.20:7420/remote");

  const dns = api.parseAwayAddress("Home-Box.Tail9c2a.ts.net");
  assert.equal(dns.ok, true);
  assert.equal(dns.remoteUrl, "http://home-box.tail9c2a.ts.net:7420/remote");

  const httpsServe = api.parseAwayAddress("https://home-box.tail9c2a.ts.net/anything?foo=1#pair=482913");
  assert.equal(httpsServe.ok, true);
  assert.equal(httpsServe.remoteUrl, "https://home-box.tail9c2a.ts.net/remote");
  assert.equal(httpsServe.launchUrl, "https://home-box.tail9c2a.ts.net/remote#pair=482913");

  const lan = api.parseAwayAddress("192.168.1.50");
  assert.equal(lan.ok, true);
  assert.equal(lan.kind, "lan");
  assert.match(lan.note ?? "", /home Wi-Fi/);

  // Reject open redirects, public IPs, decimal IP tricks, bare hostnames, pair codes, and bad schemes.
  for (const [bad, pattern] of [
    ["https://evil.example.com", /public web address/],
    ["8.8.8.8", /home’s internet address/],
    ["http://134744072", /home’s internet address/],
    ["my-mac", /ending in \.ts\.net/],
    ["ts.net", /public web address/],
    ["482913", /pairing code/],
    ["javascript:alert(1)", /http or https/],
    ["http://user:pass@100.64.10.20:7420", /username or password/],
  ] as const) {
    const res = api.parseAwayAddress(bad);
    assert.equal(res.ok, false, `must reject ${bad}`);
    assert.match(res.error ?? "", pattern, `helpful message for ${bad}`);
  }

  const handoff = api.parseAwayHandoff("#v=1&away=http%3A%2F%2F100.64.10.20%3A7420&home=http%3A%2F%2Fvelvet.local%3A7420&name=Living%20Room");
  assert.ok(handoff);
  assert.deepEqual({ ...handoff }, {
    name: "Living Room",
    away: "http://100.64.10.20:7420/remote",
    home: "http://velvet.local:7420/remote",
  });
  assert.equal(api.parseAwayHandoff("#away=https://evil.com"), null);
});
