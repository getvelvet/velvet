import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

test("site lane reuses only complete installs for unchanged inputs", { skip: process.platform === "win32" }, (t) => {
  const root = mkdtempSync(join(tmpdir(), "velvet-verify-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const dir of ["scripts", "site", "web-remote"]) mkdirSync(join(root, dir));
  copyFileSync(new URL("../../scripts/verify.sh", import.meta.url), join(root, "scripts/verify.sh"));
  writeFileSync(join(root, "web-remote/app.js"), "");
  writeFileSync(join(root, "site/package.json"), "{}");
  const lock = join(root, "site/package-lock.json");
  writeFileSync(lock, '{"packages":{"":{}}}');
  // Simulate npm's platform-specific hidden lock and count installs without a registry.
  writeFileSync(join(root, "npm"), `#!/bin/sh
set -eu
case "$1" in
  --version) echo 11.0.0 ;;
  ci)
    echo ci >> ../calls
    mkdir -p node_modules/.bin node_modules/@types/node
    echo '{"packages":{}}' > node_modules/.package-lock.json
    touch node_modules/dependency-present node_modules/.bin/tsc node_modules/.bin/wrangler node_modules/@types/node/index.d.ts
    chmod +x node_modules/.bin/*
    exit "$FAIL_INSTALL" ;;
  ls) test -f node_modules/dependency-present ;;
  run|test) echo "$*" >> ../checks ;;
  *) exit 2 ;;
esac
`, { mode: 0o755 });
  function verify(installs: number, fail = false) {
    const result = spawnSync("bash", ["scripts/verify.sh", "--lane", "site"], {
      cwd: root, encoding: "utf8",
      env: { HOME: root, PATH: `${root}:${process.env.PATH}`, FAIL_INSTALL: fail ? "1" : "0" },
    });
    assert.equal(result.status, fail ? 1 : 0, result.stderr);
    assert.equal(readFileSync(join(root, "calls"), "utf8"), "ci\n".repeat(installs));
  }
  verify(1);
  verify(1);
  writeFileSync(lock, '{"packages":{"":{}},"lockfileVersion":3}');
  verify(2);
  rmSync(join(root, "site/node_modules/.bin/tsc"));
  verify(3, true);
  verify(4);
  rmSync(join(root, "site/node_modules/@types/node/index.d.ts"));
  verify(5);
  rmSync(join(root, "site/node_modules/dependency-present"));
  verify(6);
  writeFileSync(join(root, "site/package.json"), '{"name":"changed"}');
  verify(7);
  assert.equal(readFileSync(join(root, "checks"), "utf8"), "run typecheck\ntest\n".repeat(7));
});
