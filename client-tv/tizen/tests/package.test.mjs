// What ships: the staged page, config.xml, a reproducible .wgt, and the script that signs it.
// Needs python3 and the Wasm cores (`zig build wasm`, then scripts/stage-web-tv.py --sync-core).
import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync, spawnSync } from "node:child_process";
import { es5Violations } from "../../web-shell/tests/es5.mjs";
import { read } from "./harness.mjs";

const ROOT = path.resolve(import.meta.dirname, "../../..");
const STAGER = path.join(ROOT, "scripts/stage-web-tv.py");
const SIDELOAD = path.join(ROOT, "scripts/sideload-tizen.sh");
const temp = t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "velvet-tizen-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
};
const stage = (...args) => spawnSync("python3", [STAGER, ...args], { encoding: "utf8" });
const sha = file => crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const list = dir => fs.readdirSync(dir, { recursive: true, withFileTypes: true })
  .filter(e => e.isFile()).map(e => path.relative(dir, path.join(e.parentPath, e.name))).sort();

test("Tizen's scripts are ES5, like the shell they join", () => {
  for (const file of ["platform.js", "avplay-video.js"]) assert.deepEqual(es5Violations(read("tizen/js/" + file)), [], file);
});

test("two builds are the same bytes, and hold the shell, Tizen's own files and the licenses", t => {
  const dir = temp(t);
  const [one, two] = ["one.wgt", "two.wgt"].map(name => path.join(dir, name));
  for (const out of [one, two]) {
    const result = stage("--platform", "tizen", "--version", "1.2.3", "--wgt", out);
    assert.equal(result.status, 0, result.stderr);
    fs.utimesSync(out, 0, 0);
  }
  assert.equal(sha(one), sha(two));

  const app = path.join(dir, "app");
  assert.equal(stage("--check-wgt", one, "--version", "1.2.3", "--out", app).status, 0);
  const files = list(app);
  for (const name of ["LICENSE", "LICENSE-MIT", "THIRD_PARTY_NOTICES.md", "config.xml", "icon.png", "js/avplay-video.js", "wasm/velvet_core.wasm"]) {
    assert.ok(files.includes(name), name);
  }
  assert.ok(!files.some(f => /tests|README|dist|appinfo|assets\//.test(f)), files.join(" "));
  const png = fs.readFileSync(path.join(app, "icon.png"));
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [512, 512]);
  assert.match(fs.readFileSync(path.join(app, "config.xml"), "utf8"), /<widget [^>]*version="1\.2\.3"/);
  assert.match(fs.readFileSync(path.join(app, "js/app.js"), "utf8"), /var APP_VERSION = "1\.2\.3";/);

  // Shared files are the shared files.
  const lg = path.join(dir, "lg");
  assert.equal(stage("--platform", "webos", "--version", "1.2.3", "--out", lg).status, 0);
  const own = new Set(["index.html", "js/platform.js"]);
  for (const name of list(lg).filter(f => files.includes(f) && !own.has(f))) {
    assert.equal(sha(path.join(lg, name)), sha(path.join(app, name)), name);
  }
});

test("the staged page loads Samsung's API first, allows it and AVPlay, and every file it names exists", t => {
  const app = path.join(temp(t), "app");
  assert.equal(stage("--platform", "tizen", "--out", app).status, 0);
  const html = fs.readFileSync(path.join(app, "index.html"), "utf8");
  const scripts = [...html.matchAll(/<script src="([^"]+)">/g)].map(m => m[1]);
  assert.deepEqual(scripts.slice(2, 5), ["$WEBAPIS/webapis/webapis.js", "js/avplay-video.js", "js/platform.js"]);
  for (const src of scripts.slice(3)) assert.ok(fs.existsSync(path.join(app, src)), src);
  const policy = Object.fromEntries(html.match(/Content-Security-Policy" content="([^"]+)"/)[1].split(";").filter(Boolean)
    .map(rule => rule.trim().split(/ (.*)/)));
  assert.equal(policy["script-src"], "'self' file: 'unsafe-eval' 'wasm-unsafe-eval'");
  assert.equal(policy["object-src"], "'self'");

  const lg = path.join(temp(t), "lg");
  assert.equal(stage("--platform", "webos", "--out", lg).status, 0);
  assert.equal(fs.readFileSync(path.join(lg, "index.html"), "utf8"), read("web-shell/index.html"), "LG gets none of it");
});

test("a package that is not Velvet's, or not whole, is refused", t => {
  const dir = temp(t);
  const good = path.join(dir, "good.wgt");
  assert.equal(stage("--platform", "tizen", "--version", "1.2.3", "--wgt", good).status, 0);
  assert.match(stage("--check-wgt", good, "--version", "9.9.9").stderr, /expected '9\.9\.9'/);
  const edit = `
import sys, zipfile
src, dst, how = sys.argv[1:]
with zipfile.ZipFile(src) as a, zipfile.ZipFile(dst, "w") as b:
    for i in a.infolist():
        data = a.read(i)
        if how == "id" and i.filename == "config.xml": data = data.replace(b"getvelvet0", b"somebody00")
        if how == "without:" + i.filename: continue
        if how == "empty:" + i.filename: data = b""
        if how == "doctype" and i.filename == "config.xml": data = data.replace(b"<widget", b'<!DOCTYPE x [<!ENTITY a "b">]><widget', 1)
        b.writestr(i, data)
    if how == "traversal": b.writestr("../evil.js", "x")
    if how == "symlink":
        link = zipfile.ZipInfo("js/link.js"); link.external_attr = 0o120777 << 16; b.writestr(link, "/etc/passwd")
    if how == "signed":
        b.writestr("author-signature.xml", "x"); b.writestr("signature1.xml", "x")
`;
  for (const [how, why] of [["id", /app id 'somebody00\.Velvet'/], ["without:LICENSE", /missing or empty LICENSE$/m],
    // Whatever index.html loads.
    ...["js/core-host.js", "js/player.js", "js/abi_layout.js", "styles.css"].flatMap(name =>
      ["without:", "empty:"].map(how => [how + name, new RegExp(`missing or empty ${name.replace(".", "\\.")}$`, "m")])),
     ["doctype", /unexpected config\.xml/],
    ["traversal", /unexpected path/], ["symlink", /links and special files/], ["signed", null]]) {
    const bad = path.join(dir, how.replace(/\W/g, "-") + ".wgt"), out = bad + ".d";
    execFileSync("python3", ["-c", edit, good, bad, how]);
    const result = stage("--check-wgt", bad, "--out", out);
    if (why) {
      assert.notEqual(result.status, 0, how);
      assert.match(result.stderr, why);
      assert.ok(!fs.existsSync(out), how);
    } else {
      assert.equal(result.status, 0, result.stderr);
      assert.ok(!list(out).some(f => /signature/.test(f)), "someone else's signatures never get signed over");
    }
  }
});

test("sideload-tizen.sh signs with the owner's profile, installs, launches, and believes no false success", t => {
  const dir = temp(t);
  const bin = path.join(dir, "bin"), log = path.join(dir, "log");
  fs.mkdirSync(bin);
  const tool = (name, body) => fs.writeFileSync(path.join(bin, name), `#!/bin/bash\necho "${name} $*" >> "${log}"\n${body}\n`, { mode: 0o755 });
  const signs = `
if [[ "$1" == package ]]; then
  out=""; while [[ "$1" != -- ]]; do [[ "$1" == -o ]] && out="$2"; shift; done
  (cd "$2" && touch author-signature.xml signature1.xml && python3 -m zipfile -c "$out/Velvet.wgt" author-signature.xml signature1.xml config.xml)
fi`;
  const wgt = path.join(dir, "velvet.wgt");
  assert.equal(stage("--platform", "tizen", "--wgt", wgt).status, 0);
  const run = (...args) => {
    fs.rmSync(log, { force: true });
    const result = spawnSync("bash", [SIDELOAD, ...args], { encoding: "utf8", env: { ...process.env, HOME: dir, PATH: bin + ":" + process.env.PATH } });
    return { ...result, calls: fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n") : [] };
  };
  const install = ["--wgt", wgt, "--profile", "mine", "--tv", "192.0.2.7"];

  assert.equal(run("--wgt", wgt, "--pack-only").status, 0);
  assert.equal(run("--wgt", wgt, "--tv", "192.0.2.7").status, 2, "no profile, no install");

  tool("sdb", `[[ "$1" != devices ]] || printf '192.0.2.7:26101\\tdevice\\tQ80\\n'`);
  tool("tizen", signs);
  const ok = run(...install);
  assert.equal(ok.status, 0, ok.stderr);
  assert.deepEqual(ok.calls.map(c => c.split(" ").slice(0, 2).join(" ")), ["tizen package", "sdb connect", "sdb devices", "tizen install", "tizen run"]);
  assert.match(ok.calls[0], / -s mine /);
  assert.match(ok.calls.at(-1), / -p getvelvet0\.Velvet$/);

  tool("tizen", signs + `\n[[ "$1" != install ]] || echo "install failed[118, -12], reason: Check certificate error"`);
  const refused = run(...install);
  assert.equal(refused.status, 1);
  assert.match(refused.stderr, /DUID/);

  tool("tizen", "true");
  assert.match(run(...install).stderr, /no signed package/);
  tool("tizen", signs);
  tool("sdb", `[[ "$1" != devices ]] || printf '192.0.2.7:26101\\toffline\\tQ80\\n'`);
  assert.match(run(...install).stderr, /Developer Mode/);
});
