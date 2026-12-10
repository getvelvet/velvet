// scripts/sideload-webos.sh --ipk: checks a prebuilt package, then uploads and installs it with
// the same steps as a freshly packed one. ssh and scp are stand-ins, so no TV is involved.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";

const script = join(dirname(fileURLToPath(import.meta.url)), "../../scripts/sideload-webos.sh");
const skip = process.platform === "win32" ? "POSIX shell script tests run on Unix" : false;

let root = "";
before(() => {
  root = mkdtempSync(join(tmpdir(), "velvet-ipk-"));
  const bin = join(root, "bin");
  mkdirSync(bin);
  mkdirSync(join(root, "home"));
  // Both stand-ins log their arguments; ssh answers the launch call the way a TV does.
  writeFileSync(join(bin, "scp"), `#!/bin/sh\necho "scp $*" >> "${root}/calls.log"\n`);
  writeFileSync(join(bin, "ssh"), `#!/bin/sh\necho "ssh $*" >> "${root}/calls.log"\ncat >/dev/null\necho '{"returnValue":true}'\n`);
  for (const tool of ["scp", "ssh"]) chmodSync(join(bin, tool), 0o755);
});
after(() => rmSync(root, { recursive: true, force: true }));

function run(...args: string[]) {
  rmSync(join(root, "calls.log"), { force: true });
  const result = spawnSync("bash", [script, ...args], {
    cwd: root,
    encoding: "utf8",
    env: { PATH: `${join(root, "bin")}:${process.env.PATH}`, HOME: join(root, "home") },
  });
  const log = join(root, "calls.log");
  return { ...result, calls: existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : [] };
}

interface TarEntry {
  name: string;
  body?: string;
  type?: "0" | "2" | "5";
  link?: string;
}

/** A minimal ustar archive, gzipped, so a test can hold entries the tar command would refuse. */
function tgz(entries: TarEntry[]): Buffer<ArrayBuffer> {
  const blocks: Buffer[] = [];
  for (const { name, body = "", type = "0", link = "" } of entries) {
    const header = Buffer.alloc(512);
    header.write(name, 0);
    header.write("0000644\0", 100);
    header.write("0000000\0", 108);
    header.write("0000000\0", 116);
    header.write(`${Buffer.byteLength(body).toString(8).padStart(11, "0")}\0`, 124);
    header.write("00000000000\0", 136);
    header.write("        ", 148);
    header.write(type, 156);
    header.write(link, 157);
    header.write("ustar\0" + "00", 257);
    const sum = header.reduce((total, byte) => total + byte, 0);
    header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148);
    blocks.push(header, Buffer.from(body), Buffer.alloc((512 - (Buffer.byteLength(body) % 512)) % 512));
  }
  blocks.push(Buffer.alloc(1024));
  return Buffer.from(spawnSync("gzip", ["-c"], { input: Buffer.concat(blocks) }).stdout);
}

function ar(members: [string, Buffer<ArrayBuffer>][]): Buffer {
  const parts = [Buffer.from("!<arch>\n")];
  for (const [name, data] of members) {
    parts.push(Buffer.from(`${name.padEnd(16)}${"0".padEnd(12)}${"0".padEnd(6)}${"0".padEnd(6)}${"100644".padEnd(8)}${String(data.length).padEnd(10)}\`\n`), data);
    if (data.length % 2) parts.push(Buffer.from("\n"));
  }
  return Buffer.concat(parts);
}

const APP = "./usr/palm/applications/tv.getvelvet";
const appinfo = (over: Record<string, string> = {}) => JSON.stringify({ id: "tv.getvelvet", version: "1.2.3", ...over });
const goodEntries = (): TarEntry[] => [
  { name: "./", type: "5" },
  { name: `${APP}/`, type: "5" },
  { name: `${APP}/appinfo.json`, body: appinfo() },
  { name: `${APP}/index.html`, body: "<!doctype html>" },
];

function ipk(name: string, entries: TarEntry[]): string {
  const path = join(root, name);
  writeFileSync(path, ar([["debian-binary", Buffer.from("2.0\n")], ["control.tar.gz", tgz([{ name: "./control", body: "Package: tv.getvelvet\n" }])], ["data.tar.gz", tgz(entries)]]));
  return path;
}

test("--ipk stages and uploads a private copy and installs it under its own id, version, and sha256", { skip }, () => {
  const path = ipk("velvet-webos.ipk", goodEntries());
  const result = run("--ipk", "velvet-webos.ipk", "--tv", "192.0.2.7", "--port", "22", "--user", "root");
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Using prebuilt: .*\[id=tv\.getvelvet version=1\.2\.3 sha256=[0-9a-f]{12}\]/);
  assert.match(result.stdout, /Done: tv\.getvelvet v1\.2\.3 installed on 192\.0\.2\.7/);
  assert.equal(result.calls.length, 3, "upload, install, launch");
  assert.ok(!result.calls[0]!.includes(` ${path} `), "uploads staged copy instead of re-opening original path");
  assert.match(result.calls[0]!, /\/package\.ipk root@192\.0\.2\.7:\/tmp\/tv\.getvelvet_1\.2\.3\.ipk$/);
  assert.match(result.calls[1]!, /bash -s -- tv\.getvelvet \/tmp\/tv\.getvelvet_1\.2\.3\.ipk [0-9a-f]{64}$/);
  assert.ok(result.calls[2]!.includes('applicationManager/launch \'{"id":"tv.getvelvet"}\''), result.calls[2]);
});

test("--ipk reads ar member names with the GNU trailing slash", { skip }, () => {
  const path = join(root, "gnu.ipk");
  writeFileSync(path, ar([["debian-binary/", Buffer.from("2.0\n")], ["data.tar.gz/", tgz(goodEntries())]]));
  const result = run("--ipk", path, "--pack-only");
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(result.calls, [], "--pack-only checks the package and stops");
});

test("--ipk refuses anything that is not a plain file holding a Velvet package", { skip }, () => {
  ipk("good.ipk", goodEntries());
  symlinkSync(join(root, "good.ipk"), join(root, "link.ipk"));
  mkdirSync(join(root, "dir.ipk"));
  writeFileSync(join(root, "text.ipk"), "not an archive");
  writeFileSync(join(root, "cut.ipk"), readFileSync(join(root, "good.ipk")).subarray(0, 300));
  writeFileSync(join(root, "nodata.ipk"), ar([["debian-binary", Buffer.from("2.0\n")]]));
  ipk("other.ipk", [{ name: "./usr/palm/applications/com.example.app/appinfo.json", body: appinfo({ id: "com.example.app" }) }]);
  ipk("mismatch.ipk", [{ name: `${APP}/appinfo.json`, body: appinfo({ id: "tv.getvelvet.webos" }) }]);
  ipk("version.ipk", [{ name: `${APP}/appinfo.json`, body: appinfo({ version: "1.2.3; reboot" }) }]);
  ipk("noinfo.ipk", [{ name: `${APP}/index.html`, body: "x" }]);
  ipk("badjson.ipk", [{ name: `${APP}/appinfo.json`, body: "{" }]);
  ipk("traversal.ipk", [...goodEntries(), { name: `${APP}/../../../../etc/passwd`, body: "x" }]);
  ipk("absolute.ipk", [...goodEntries(), { name: "/etc/passwd", body: "x" }]);
  ipk("outside.ipk", [...goodEntries(), { name: "./etc/passwd", body: "x" }]);
  ipk("service.ipk", [...goodEntries(), { name: "./usr/palm/services/com.evil/service.js", body: "x" }]);
  ipk("inner-link.ipk", [...goodEntries(), { name: `${APP}/js`, type: "2", link: "/etc" }]);
  writeFileSync(
    join(root, "extra-ar.ipk"),
    ar([
      ["debian-binary", Buffer.from("2.0\n")],
      ["control.tar.gz", tgz([{ name: "./control", body: "Package: tv.getvelvet\n" }])],
      ["data.tar.gz", tgz(goodEntries())],
      ["extra.bin", Buffer.from("nope")],
    ]),
  );
  writeFileSync(
    join(root, "postinst.ipk"),
    ar([
      ["debian-binary", Buffer.from("2.0\n")],
      [
        "control.tar.gz",
        tgz([
          { name: "./control", body: "Package: tv.getvelvet\n" },
          { name: "./postinst", body: "#!/bin/sh\necho bad\n" },
        ]),
      ],
      ["data.tar.gz", tgz(goodEntries())],
    ]),
  );
  writeFileSync(
    join(root, "pkg-mismatch.ipk"),
    ar([
      ["debian-binary", Buffer.from("2.0\n")],
      ["control.tar.gz", tgz([{ name: "./control", body: "Package: com.example.other\n" }])],
      ["data.tar.gz", tgz(goodEntries())],
    ]),
  );

  for (const [name, message] of [
    ["missing.ipk", /not found/],
    ["link.ipk", /not a symlink/],
    ["dir.ipk", /not a regular file/],
    ["text.ipk", /not an \.ipk/],
    ["cut.ipk", /truncated archive|no data\.tar\.gz/],
    ["nodata.ipk", /no data\.tar\.gz/],
    ["other.ipk", /not a Velvet package/],
    ["mismatch.ipk", /does not match the package layout/],
    ["version.ipk", /invalid version/],
    ["noinfo.ipk", /exactly one appinfo\.json/],
    ["badjson.ipk", /unreadable package contents/],
    ["traversal.ipk", /unexpected path/],
    ["absolute.ipk", /unexpected path/],
    ["outside.ipk", /unexpected path/],
    ["service.ipk", /unexpected path/],
    ["inner-link.ipk", /links and special files/],
    ["extra-ar.ipk", /unexpected ar members/],
    ["postinst.ipk", /unexpected entry in control archive/],
    ["pkg-mismatch.ipk", /does not match app id/],
  ] as const) {
    const result = run("--ipk", name, "--tv", "192.0.2.7", "--port", "22");
    assert.equal(result.status, 1, `${name}: ${result.stdout}`);
    assert.match(result.stderr, message, name);
    assert.deepEqual(result.calls, [], `${name}: nothing is sent to the TV`);
  }
});

test("--ipk rejects build options and a missing path, and --help documents it", { skip }, () => {
  const path = ipk("opts.ipk", goodEntries());
  for (const extra of [["--build"], ["--debug"], ["--version", "9.9.9"]]) {
    const result = run("--ipk", path, "--tv", "192.0.2.7", ...extra);
    assert.equal(result.status, 2, extra.join(" "));
    assert.match(result.stderr, /installs a package as is/);
  }
  assert.equal(run("--ipk").status, 2);
  assert.equal(run("--ipk", path).status, 2, "--tv is still required");
  const help = run("--help");
  assert.equal(help.status, 0);
  assert.match(help.stdout, /--ipk PATH/);

  const dup = join(root, "dup-ar.ipk");
  writeFileSync(
    dup,
    ar([
      ["debian-binary", Buffer.from("2.0\n")],
      ["data.tar.gz", tgz(goodEntries())],
      ["data.tar.gz/", tgz(goodEntries())],
    ]),
  );
  const dupRes = run("--ipk", dup, "--tv", "192.0.2.7", "--port", "22");
  assert.equal(dupRes.status, 1);
  assert.match(dupRes.stderr, /duplicate or invalid ar member/);
  assert.deepEqual(dupRes.calls, []);
});
