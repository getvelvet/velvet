"""Regression tests for the local Android ELF and Windows GNU checks."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import ndk_tools
sys.path.pop(0)


def executable(path: Path, body: str = "exit 1") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/sh\n" + body + "\n", encoding="utf-8")
    path.chmod(0o755)
    return path


@unittest.skipUnless(os.name == "posix", "local verification uses POSIX build tools")
class NativeToolsTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="native tools ")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        env = patch.dict(os.environ, {"PATH": str(self.bin), "HOME": str(self.root)}, clear=True)
        env.start()
        self.addCleanup(env.stop)

    @patch.object(sys, "platform", "darwin")
    def test_apple_nm_cannot_mask_the_pinned_ndk(self):
        executable(self.bin / "nm")
        build = (ROOT / "client-tv/engine/build.zig").read_text(encoding="utf-8")
        pin = re.search(r'DEFAULT_NDK_VERSION\s*=\s*"([^"]+)"', build)[1]
        ndks = self.root / "Library/Android/sdk/ndk"
        tools = Path("toolchains/llvm/prebuilt/darwin-x86_64/bin")
        pinned = executable(ndks / pin / tools / "llvm-nm")
        next_nm = executable(ndks / "100.1" / tools / "llvm-nm")
        executable(ndks / "99.9" / tools / "llvm-nm")
        self.assertEqual(ndk_tools.binutil("nm"), str(pinned))
        pinned.unlink()
        self.assertEqual(ndk_tools.binutil("nm"), str(next_nm))
        os.environ["ANDROID_NDK_HOME"] = str(self.root / "explicit")
        reader = executable(self.root / "explicit" / tools / "llvm-readelf")
        self.assertEqual(ndk_tools.binutil("readelf"), str(reader))
        # Resolving the symlink would switch LLVM to the MS resource compiler CLI.
        rc = executable(reader.with_name("llvm-rc"))
        windres = rc.with_name("llvm-windres")
        windres.symlink_to(rc)
        self.assertEqual(ndk_tools.binutil("windres"), str(windres))

    @patch.object(sys, "platform", "linux")
    def test_existing_gnu_tools_take_precedence(self):
        for name in ("readelf", "nm", "windres"):
            executable(self.bin / ("llvm-" + name))
            gnu = executable(self.bin / name)
            self.assertEqual(ndk_tools.binutil(name), str(gnu))

    def test_cross_uses_target_local_windres_and_native_apple_compiler(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("verify.sh", "ndk_tools.py"):
            shutil.copy(ROOT / "scripts" / name, scripts)
        for name in ("bash", "cat", "chmod", "dirname", "grep", "mkdir"):
            (self.bin / name).symlink_to(shutil.which(name, path=os.defpath))
        (self.bin / "python3").symlink_to(sys.executable)
        executable(self.bin / "uname", "echo Darwin")
        executable(self.bin / "rustup", "echo x86_64-pc-windows-gnu; echo aarch64-apple-darwin")
        executable(self.bin / "zig")
        executable(self.bin / "llvm-windres", 'test "$1" = --target=pe-x86-64 && test "$2" = "file with spaces.rc"')
        executable(self.bin / "cargo", """
case "$*" in
  *windows-gnu*) test -x "$AR_x86_64_pc_windows_gnu" && windres "file with spaces.rc" ;;
  *apple-darwin*) test -z "$CC_aarch64_apple_darwin" && ! command -v windres ;;
  *) exit 1 ;;
esac""")
        result = subprocess.run(["bash", str(scripts / "verify.sh"), "--cross"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Clippy for aarch64-apple-darwin", result.stdout)
