#!/usr/bin/env python3
"""Assemble the installable app tree for a web-based TV client.

`client-tv/web-shell/` holds everything the TVs share. Each platform directory adds only its own
manifest, icons and adapter scripts. This overlays the two into one flat app root, stamps the
version, and adds the license files every package has to carry.

    stage-web-tv.py --sync-core                                 copy `zig build wasm` output in
    stage-web-tv.py --platform webos --out DIR [--version X.Y.Z] [--debug]
    stage-web-tv.py --platform tizen --wgt FILE [--version X.Y.Z]
    stage-web-tv.py --check-wgt FILE [--version X.Y.Z] [--out DIR]

The .wgt is unsigned: Samsung TVs install only what the owner signed with their own certificate
(scripts/sideload-tizen.sh does that). The same files give the same .wgt
bytes on any machine.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import stat
import sys
import xml.etree.ElementTree as ET
import zipfile
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHELL = ROOT / "client-tv/web-shell"
CORE_OUT = ROOT / "client-tv/engine/zig-out/web"
CORES = ("velvet_core.wasm", "velvet_core_simd.wasm")

SHELL_TOP = {"index.html", "styles.css", "audio", "fonts", "js", "wasm"}
PLATFORMS = {
    "webos": {"dir": ROOT / "client-tv/webos", "top": {"appinfo.json", "assets", "js"}, "manifest": "appinfo.json",
              # Generated here before web-shell/ existed, and ignored by git, so old checkouts still have it.
              "legacy": {"wasm"}},
    "tizen": {"dir": ROOT / "client-tv/tizen", "top": {"config.xml", "js"}, "manifest": "config.xml"},
}
TIZEN_APP_ID = "getvelvet0.Velvet"
TIZEN_ICON = ROOT / "web-remote/icons/icon-512.png"
# Added by `tizen package` when it signs.
SIGNATURE = re.compile(r"(author-signature|signature[0-9]+)\.xml")
MAX_WGT_BYTES = 128 * 1024 * 1024
MAX_WGT_CONTENT = 256 * 1024 * 1024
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


def collect(base: Path, allowed: set[str], legacy: set[str] = frozenset()) -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for top in sorted(base.iterdir()):
        if top.name in NOT_SHIPPED or top.name in legacy:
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


class PageFiles(HTMLParser):
    """The app's own scripts and stylesheets that a page loads, as paths from the app root."""

    def __init__(self, html: bytes) -> None:
        super().__init__()
        self.names: list[str] = []
        self.feed(html.decode("utf-8", "replace"))
        self.close()

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attr = dict(attrs)
        if tag == "script":
            url = attr.get("src")
        elif tag == "link" and "stylesheet" in (attr.get("rel") or "").lower().split():
            url = attr.get("href")
        else:
            return
        # $WEBAPIS is Samsung's, on the TV itself.
        if url and not re.match(r"\$WEBAPIS/|https?:|//", url, re.I):
            self.names.append(re.sub(r"^(\./|/)+|[?#].*$", "", url))


def stamp_webos(files: dict[str, bytes], version: str | None, debug: bool) -> str:
    appinfo = json.loads(files["appinfo.json"])
    if version:
        appinfo["version"] = version
    appinfo["inspectable"] = debug
    files["appinfo.json"] = (json.dumps(appinfo, indent=2) + "\n").encode("utf-8")
    return str(appinfo["version"])


def stamp_tizen(files: dict[str, bytes], version: str | None, debug: bool) -> str:
    if debug:
        raise StageError("--debug is for webOS; a sideloaded Tizen app is always inspectable (`sdb shell 0 debug`)")
    if version:
        replace_once(files, "config.xml", r'(?<=/tizen" )version="[^"]+"', f'version="{version}"')
    files["icon.png"] = TIZEN_ICON.read_bytes()
    # Samsung's API lives outside the app, at a file: path the TV puts in place of $WEBAPIS, and
    # AVPlay draws through an <object>. The shared policy allows neither.
    replace_once(
        files, "index.html", r"script-src 'self' 'unsafe-eval' 'wasm-unsafe-eval';",
        "script-src 'self' file: 'unsafe-eval' 'wasm-unsafe-eval'; object-src 'self';",
    )
    replace_once(
        files, "index.html", r'^  <script src="js/platform\.js"></script>$',
        '  <script src="$WEBAPIS/webapis/webapis.js"></script>\n'
        '  <script src="js/avplay-video.js"></script>\n'
        '  <script src="js/platform.js"></script>',
    )
    return ET.fromstring(files["config.xml"]).get("version", "")


STAMP = {"webos": stamp_webos, "tizen": stamp_tizen}


def build(platform: str, version: str | None = None, debug: bool = False) -> dict[str, bytes]:
    """Every file of the app root, by relative path."""
    spec = PLATFORMS[platform]
    files = collect(SHELL, SHELL_TOP)
    overlay = collect(spec["dir"], spec["top"], spec.get("legacy", frozenset()))
    clash = sorted(files.keys() & overlay.keys())
    if clash:
        raise StageError(f"{platform} redefines shared files: {', '.join(clash)}")
    files.update(overlay)

    needed = [f"wasm/{name}" for name in CORES] + ["index.html", "styles.css", "js/app.js", "js/abi_layout.js", spec["manifest"]]
    missing = [name for name in needed if name not in files]
    if missing:
        raise StageError(f"missing {', '.join(missing)}; build the core with `zig build wasm`, then run --sync-core")

    version = STAMP[platform](files, version, debug)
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


def write_wgt(files: dict[str, bytes], out: Path) -> None:
    out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out, "w") as zf:
        for name in sorted(files):
            entry = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            # Stored, because compressed bytes differ between zlib builds. Signing repacks it anyway.
            entry.compress_type = zipfile.ZIP_STORED
            entry.create_system = 3
            entry.external_attr = (stat.S_IFREG | 0o644) << 16
            zf.writestr(entry, files[name])


def read_wgt(path: Path, version: str | None) -> dict[str, bytes]:
    """The files of a Velvet .wgt without its signatures. Refuses anything else."""

    def refuse(why: str) -> StageError:
        return StageError(f"refusing {path}: {why}")

    if path.is_symlink() or not path.is_file():
        raise refuse("not a regular file")
    if path.stat().st_size > MAX_WGT_BYTES:
        raise refuse("larger than 128 MiB")
    files: dict[str, bytes] = {}
    try:
        with zipfile.ZipFile(path) as zf:
            if sum(entry.file_size for entry in zf.infolist()) > MAX_WGT_CONTENT:
                raise refuse("contents exceed 256 MiB")
            for entry in zf.infolist():
                name = entry.filename
                kind = stat.S_IFMT(entry.external_attr >> 16)
                if entry.is_dir():
                    continue
                if name.startswith("/") or "\\" in name or any(p in ("", ".", "..") for p in name.split("/")):
                    raise refuse(f"unexpected path {name!r}")
                if kind not in (0, stat.S_IFREG):
                    raise refuse(f"links and special files are not allowed: {name!r}")
                if name in files:
                    raise refuse(f"duplicate entry {name!r}")
                files[name] = zf.read(entry)
    except (zipfile.BadZipFile, OSError, RuntimeError, NotImplementedError, EOFError) as exc:
        raise refuse(f"unreadable archive ({exc})") from exc

    needed = ["config.xml", "index.html", "icon.png", "js/app.js", "js/platform.js", "js/avplay-video.js", *LICENSES]
    needed += [f"wasm/{name}" for name in CORES]
    # Without any one of its scripts the app does not start.
    needed += [name for name in PageFiles(files.get("index.html", b"")).names if name not in needed]
    empty = [name for name in needed if not files.get(name)]
    if empty:
        raise refuse(f"missing or empty {', '.join(empty)}")
    config = files["config.xml"]
    if len(config) > 64 * 1024 or b"<!" in config.replace(b"<!--", b""):
        raise refuse("unexpected config.xml")
    try:
        widget = ET.fromstring(config)
    except ET.ParseError as exc:
        raise refuse(f"unreadable config.xml ({exc})") from exc
    app = widget.find("{http://tizen.org/ns/widgets}application")
    app_id = None if app is None else app.get("id")
    if app_id != TIZEN_APP_ID:
        raise refuse(f"app id {app_id!r} is not {TIZEN_APP_ID}")
    found = widget.get("version", "")
    if version and found != version:
        raise refuse(f"version {found!r}, expected {version!r}")
    if re.findall(rb'^  var APP_VERSION = "([^"]+)";$', files["js/app.js"], re.M) != [found.encode()]:
        raise refuse("js/app.js and config.xml disagree on the version")
    return {name: data for name, data in files.items() if not SIGNATURE.fullmatch(name)}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--sync-core", action="store_true", help="copy the built Wasm cores and ABI table into web-shell first")
    ap.add_argument("--platform", choices=sorted(PLATFORMS))
    ap.add_argument("--out", type=Path, help="empty or new directory for the app tree")
    ap.add_argument("--wgt", type=Path, help="write an unsigned Tizen package here")
    ap.add_argument("--check-wgt", type=Path, metavar="FILE", help="validate a Tizen package; with --out, unpack it unsigned")
    ap.add_argument("--version", help="MAJOR.MINOR.PATCH; defaults to the platform manifest's")
    ap.add_argument("--debug", action="store_true", help="make the package inspectable")
    args = ap.parse_args()
    if not args.sync_core and not args.platform and not args.check_wgt:
        ap.error("pass --sync-core, --platform or --check-wgt")
    if args.platform and args.check_wgt:
        ap.error("--platform and --check-wgt do not combine")
    if args.wgt and args.platform != "tizen":
        ap.error("--wgt needs --platform tizen")
    if args.platform and not args.out and not args.wgt:
        ap.error("--platform needs --out or --wgt")
    if args.sync_core:
        sync_core()
    if args.platform:
        files = build(args.platform, args.version, args.debug)
        if args.out:
            write_tree(files, args.out)
        if args.wgt:
            write_wgt(files, args.wgt)
            read_wgt(args.wgt, args.version)
    if args.check_wgt:
        files = read_wgt(args.check_wgt, args.version)
        if args.out:
            write_tree(files, args.out)


if __name__ == "__main__":
    try:
        main()
    except StageError as exc:
        sys.exit(f"error: {exc}")
