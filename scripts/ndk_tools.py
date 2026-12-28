"""Find host tools for the Android ELF gate and Windows GNU cross-checks."""

from __future__ import annotations

import os
import re
import shutil
import sys
from pathlib import Path


def _ndk_roots():
    for key in ("ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"):
        if os.environ.get(key):
            yield Path(os.environ[key])

    # Match the engine's side-by-side SDK preference without another NDK pin.
    build = Path(__file__).resolve().parents[1] / "client-tv/engine/build.zig"
    version = re.search(r'DEFAULT_NDK_VERSION\s*=\s*"([^"]+)"', build.read_text(encoding="utf-8"))
    sdks = [Path(os.environ[key]) for key in ("ANDROID_HOME", "ANDROID_SDK_ROOT") if os.environ.get(key)]
    if sys.platform == "darwin":
        sdks.append(Path.home() / "Library/Android/sdk")
    elif sys.platform == "win32" and os.environ.get("LOCALAPPDATA"):
        sdks.append(Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk")
    else:
        sdks.append(Path.home() / "Android/Sdk")
    for sdk in sdks:
        root = sdk / "ndk"
        if version:
            yield root / version[1]
        versions = [d for d in root.glob("*") if re.fullmatch(r"\d+(?:\.\d+){0,3}", d.name)]
        yield from sorted(versions, key=lambda d: tuple(map(int, d.name.split("."))), reverse=True)


def ndk_sysroot() -> Path | None:
    """Use the same NDK preference as the engine and the ELF tools."""
    for ndk in _ndk_roots():
        for root in (ndk / "toolchains/llvm/prebuilt").glob("*/sysroot"):
            if root.is_dir():
                return root
    return None


def binutil(name: str) -> str:
    """Prefer host binutils on Linux. Apple's nm is for Mach-O, so try LLVM first there."""
    if name == "windres":
        candidates = ("windres", "x86_64-w64-mingw32-windres", "llvm-windres")
    elif sys.platform == "darwin":
        candidates = ("llvm-" + name, "g" + name)
    else:
        candidates = (name, "llvm-" + name)
    for command in candidates:
        if found := shutil.which(command):
            return str(Path(found).absolute())

    tag = {"darwin": "darwin-x86_64", "linux": "linux-x86_64", "win32": "windows-x86_64"}.get(sys.platform)
    if tag:
        for ndk in _ndk_roots():
            directory = ndk / "toolchains/llvm/prebuilt" / tag / "bin"
            if found := shutil.which("llvm-" + name, path=str(directory)):
                # Keep the driver name. llvm-windres is commonly a symlink to llvm-rc.
                return str(Path(found).absolute())
    if sys.platform == "darwin" and name != "windres" and (found := shutil.which(name)):
        return str(Path(found).absolute())
    raise SystemExit(f"Missing {name}. Install binutils or set ANDROID_NDK_HOME to an NDK with llvm-{name}.")


if __name__ == "__main__":
    print(binutil("windres"))
