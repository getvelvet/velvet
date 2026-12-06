import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";
import { createApp, bodyOf } from "./helpers.ts";

const APK = "https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk";

test("GET / renders the showcase with the headline, install tabs, and real captures", async () => {
  const app = createApp();
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(response.headers.get("Content-Type") ?? "", /^text\/html; charset=utf-8/);
  const html = await response.text();
  assert.match(html, /Press play\. <span class="hero-line">It just starts\.<\/span>/);
  for (const dye of ["oxblood", "ochre", "teal", "bottle", "rust"]) {
    assert.match(html, new RegExp(`id="dye-${dye}" value="${dye}"`));
  }
  assert.match(html, /role="tablist" aria-label="Install method"/);
  assert.equal(html.match(/role="tab" /g)?.length, 4);
  assert.equal(html.match(/role="tabpanel"/g)?.length, 4);
  for (const id of ["agent", "docker", "binary", "tv"]) {
    assert.match(html, new RegExp(`id="tab-${id}" aria-controls="install-${id}"`));
    assert.match(html, new RegExp(`id="install-${id}" aria-labelledby="tab-${id}"`));
  }
  assert.ok(html.includes("npx skills add getvelvet/velvet --skill velvet-setup"));
  assert.ok(html.includes("docker compose up -d"));
  assert.ok(html.includes("curl -fsSL https://getvelvet.tv/install.sh | bash"));
  assert.ok(html.includes("getvelvet.tv/apk"));
  assert.ok(html.includes("adb install -r velvet-tv.apk"));
  for (const shot of ["browse", "detail-trailer", "playback-osd", "web-remote-compact"]) assert.ok(html.includes(`/assets/screens/${shot}.webp`));
  assert.ok(html.includes("https://github.com/sponsors/0xBreadguy"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/LICENSE"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/docs/legal/TRADEMARK.md"));
  assert.ok(html.includes("https://github.com/getvelvet/velvet/blob/master/.github/SECURITY.md"));
  assert.ok(html.includes('href="/cla"'));
  assert.equal(app.github.calls.length, 0, "the home page makes no outbound request");
});

test("GET / V1 Preview renders hardware-truth proof, phone Watch Here, LG webOS preview, and shipped ledger", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes("/assets/screens/source-picker.webp"));
  assert.ok(html.includes("/assets/screens/settings-subtitles.webp"));
  assert.ok(html.includes("Optical native") && html.includes("Heavy for optical") && html.includes("Audio unverified"));
  assert.ok(html.includes("Night mix") && html.includes("Built-in subtitles"));
  assert.ok(html.includes("scripts/sideload-webos.sh --tv &lt;tv-ip&gt;"));
  assert.ok(html.includes("irm https://getvelvet.tv/install.ps1 | iex"));
  assert.ok(html.includes('href="/install.ps1"'));
  assert.ok(html.includes("Linux, macOS, and Windows"));
  assert.ok(html.includes("Shipped in V1 Preview"));
  // Media-server libraries and the household Saved list shipped: they sit in the ledger, and the
  // shipped track is no longer offered as a roadmap vote (its key stays valid for stored votes).
  assert.ok(html.includes("Jellyfin, Plex &amp; WebDAV libraries") && html.includes("Saved list"));
  assert.ok(!html.includes('value="media_adapters"'));
  assert.equal(html.match(/name="feature_keys"/g)?.length, 3);
});

test("brand rule: pages carry the Velvet v3 lockup in navigation and Notched Swatch favicon", async () => {
  const app = createApp();
  for (const path of ["/", "/cla", "/missing"]) {
    const html = await (await app.request(path)).text();
    assert.equal(html.match(/class="brand-lockup"/g)?.length, 1, `${path} shows the inline Velvet v3 lockup once`);
    assert.ok(html.includes("wordmark-swatch-against") && html.includes("wordmark-swatch-sheen"), `${path} carries dyeable Notched Swatch paths`);
    assert.ok(!html.includes("velvet-mark-"), `${path} does not hot-link retired mark image`);
    assert.ok(html.includes('rel="icon" href="/assets/brand/velvet-favicon-32.svg"'), `${path} uses the Notched Swatch favicon`);
  }
});

test("HTML responses carry a strict content security policy and no inline script or style", async () => {
  const app = createApp();
  for (const path of ["/", "/cla", "/nope"]) {
    const response = await app.request(path);
    const csp = response.headers.get("Content-Security-Policy") ?? "";
    assert.match(csp, /default-src 'none'/);
    assert.match(csp, /frame-ancestors 'none'/);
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
  for (const step of ["velvet-brain init", "velvet-brain service install", "velvet-brain setup-url"]) assert.ok(script.includes(step));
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
    assert.match(result.stdout, /velvet-brain init --config/);
    assert.match(result.stdout, /velvet-brain service install --config/);
    assert.match(result.stdout, /velvet-brain setup-url --config/);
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
  assert.ok(script.includes("Invoke-WebRequest -Uri $source -OutFile $dest -UseBasicParsing"));
  assert.ok(script.includes("Tls12"));
  assert.ok(script.indexOf("Get-FileHash") < script.indexOf("ZipFile]::OpenRead"), "SHA-256 verified before reading zip");
  assert.ok(script.indexOf("ZipFile]::OpenRead") < script.indexOf("Expand-Archive"), "Zip Slip preflight runs before Expand-Archive");
  assert.ok(
    script.indexOf("Expand-Archive") < script.indexOf("New-Item -ItemType Directory -Force"),
    "no install directory is created before verification",
  );
  for (const step of ["velvet-brain init", "velvet-brain service install", "velvet-brain doctor", "velvet-brain setup-url"]) {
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

function psFixture(engine: string) {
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
  writeFileSync(join(stage, "velvet-brain.exe"), "fake-pe-brain");
  writeFileSync(join(stage, "velvet-brainw.exe"), "fake-pe-brainw");
  writeFileSync(join(stage, "plugins", "tmdb.component.wasm"), "wasm");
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

  const runPs = (fx: ReturnType<typeof psFixture>, arch = "AMD64") => {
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

test("the home page still renders when the database is unavailable", async () => {
  const app = createApp();
  app.db.raw.exec("DROP TABLE demand_votes");
  const response = await app.request("/");
  assert.equal(response.status, 200);
  assert.match(await response.text(), /What should come next\?/);
});

test("commands wrap at slashes, never inside a flag, and copy as written", async () => {
  const html = await (await createApp().request("/")).text();
  assert.ok(html.includes('data-copy-text="npx skills add getvelvet/velvet --skill velvet-setup"'), "the copied text is the plain command");
  assert.ok(html.includes('<span class="nowrap">--skill</span>'), "a flag cannot be split across lines");
  assert.ok(html.includes('https://<wbr>github.com/<wbr>getvelvet/<wbr>velvet.git'), "a URL may wrap after a slash");
  assert.ok(!html.includes("/<wbr>/"), "never between the slashes of a scheme");
  // Stripping the wrap hints gives back exactly the command text.
  const block = /<pre id="cmd-agent"[^>]*><code>([\s\S]*?)<\/code><\/pre>/.exec(html)?.[1] ?? "";
  assert.equal(block.replace(/<[^>]+>/g, ""), "npx skills add getvelvet/velvet --skill velvet-setup");
});
