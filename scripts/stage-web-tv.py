#!/usr/bin/env python3
"""Assemble the installable app tree for a web-based TV client.

`client-tv/web-shell/` holds everything the TVs share. Each platform directory adds only its own
manifest, icons and adapter scripts. This overlays the two into one flat app root, stamps the
version, and adds the license files every package has to carry.

    stage-web-tv.py --sync-core                                 copy `zig build wasm` output in
    stage-web-tv.py --platform webos --out DIR [--version X.Y.Z] [--debug]
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHELL = ROOT / "client-tv/web-shell"
CORE_OUT = ROOT / "client-tv/engine/zig-out/web"
CORES = ("velvet_core.wasm", "velvet_core_simd.wasm")

SHELL_TOP = {"index.html", "styles.css", "audio", "fonts", "js", "wasm"}
PLATFORMS = {
    "webos": {"dir": ROOT / "client-tv/webos", "top": {"appinfo.json", "assets", "js"}, "manifest": "appinfo.json"},
}
# Source-only entries that never ship.
NOT_SHIPPED = {"tests", "dist", "README.md", ".DS_Store"}

LICENSES = {
    "LICENSE": ROOT / "LICENSE",
    "LICENSE-MIT": ROOT / "docs/legal/LICENSE-MIT",
    "THIRD_PARTY_NOTICES.md": ROOT / "docs/legal/THIRD_PARTY_NOTICES.md",
}


class StageError(Exception):
    pass


def sync_core() -> None:
    """Copy the built cores and their generated ABI table into the shell."""
    sources = [(CORE_OUT / name, SHELL / "wasm" / name) for name in CORES]
    sources.append((CORE_OUT / "abi_layout.js", SHELL / "js/abi_layout.js"))
    missing = [str(src) for src, _ in sources if not src.is_file()]
    if missing:
        raise StageError(f"missing {', '.join(missing)}; run `zig build wasm` in client-tv/engine")
    for src, dst in sources:
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)


def collect(base: Path, allowed: set[str]) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for top in sorted(base.iterdir()):
        if top.name in NOT_SHIPPED:
            continue
        if top.name not in allowed:
            raise StageError(f"unexpected entry {top.relative_to(ROOT)}; add it to the platform's list or move it out")
        for path in [top, *sorted(top.rglob("*"))]:
            if path.is_symlink():
                raise StageError(f"refusing symlink {path.relative_to(ROOT)}")
            if path.is_file() and path.name != ".DS_Store":
                files[path.relative_to(base).as_posix()] = path.read_bytes()
    return files


def replace_once(files: dict[str, bytes], name: str, pattern: str, replacement: str) -> None:
    text = files[name].decode("utf-8")
    out, count = re.subn(pattern, lambda _: replacement, text, flags=re.M)
    if count != 1:
        raise StageError(f"expected exactly one match for {pattern!r} in {name}, found {count}")
    files[name] = out.encode("utf-8")


def stamp_webos(files: dict[str, bytes], version: str | None, debug: bool) -> str:
    appinfo = json.loads(files["appinfo.json"])
    if version:
        appinfo["version"] = version
    appinfo["inspectable"] = debug
    files["appinfo.json"] = (json.dumps(appinfo, indent=2) + "\n").encode("utf-8")
    return str(appinfo["version"])


def build(platform: str, version: str | None = None, debug: bool = False) -> dict[str, bytes]:
    """Every file of the app root, by relative path."""
    spec = PLATFORMS[platform]
    files = collect(SHELL, SHELL_TOP)
    overlay = collect(spec["dir"], spec["top"])
    clash = sorted(files.keys() & overlay.keys())
    if clash:
        raise StageError(f"{platform} redefines shared files: {', '.join(clash)}")
    files.update(overlay)

    needed = [f"wasm/{name}" for name in CORES] + ["index.html", "styles.css", "js/app.js", "js/abi_layout.js", spec["manifest"]]
    missing = [name for name in needed if name not in files]
    if missing:
        raise StageError(f"missing {', '.join(missing)}; build the core with `zig build wasm`, then run --sync-core")

    version = stamp_webos(files, version, debug)
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise StageError(f"invalid version {version!r}; expected MAJOR.MINOR.PATCH")
    replace_once(files, "js/app.js", r'^  var APP_VERSION = "[^"]+";$', f'  var APP_VERSION = "{version}";')

    for name, src in LICENSES.items():
        if not src.is_file():
            raise StageError(f"missing license file {src}")
        files[name] = src.read_bytes()
    return files


def write_tree(files: dict[str, bytes], out: Path) -> None:
    if out.exists() and any(out.iterdir()):
        raise StageError(f"{out} is not empty")
    for name, data in files.items():
        dst = out / name
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(data)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--sync-core", action="store_true", help="copy the built Wasm cores and ABI table into web-shell first")
    ap.add_argument("--platform", choices=sorted(PLATFORMS))
    ap.add_argument("--out", type=Path, help="empty or new directory for the app tree")
    ap.add_argument("--version", help="MAJOR.MINOR.PATCH; defaults to the platform manifest's")
    ap.add_argument("--debug", action="store_true", help="make the package inspectable")
    args = ap.parse_args()
    if not args.sync_core and not args.platform:
        ap.error("pass --sync-core, --platform, or both")
    if args.platform and not args.out:
        ap.error("--platform needs --out")
    if args.sync_core:
        sync_core()
    if args.platform:
        write_tree(build(args.platform, args.version, args.debug), args.out)


if __name__ == "__main__":
    try:
        main()
    except StageError as exc:
        sys.exit(f"error: {exc}")
