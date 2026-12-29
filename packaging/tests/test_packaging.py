#!/usr/bin/env python3
"""Unit tests for Velvet's deterministic packaging generators and ELF and Mach-O ABI gates."""

from __future__ import annotations

import ast
import hashlib
import importlib.util
import json
import os
import pathlib
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest

import yaml

PACKAGING_DIR = pathlib.Path(__file__).resolve().parent.parent


def _load_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, PACKAGING_DIR / filename)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


gen = _load_module("generate_manifests", "generate-manifests.py")
elf = _load_module("check_elf_abi", "check-elf-abi.py")


def _synthetic_checksums(extra: list[str] | None = None, reverse: bool = False) -> tuple[str, dict[str, str]]:
    assets = [
        gen.ASSET_DARWIN_ARM64,
        gen.ASSET_DARWIN_X64,
        gen.ASSET_LINUX_ARM64,
        gen.ASSET_LINUX_X64,
        gen.ASSET_WINDOWS_X64,
        "velvet-plugins.tar.gz",
        "velvet-tv.apk",
        "velvet-webos.ipk",
        "velvet-tizen-unsigned.wgt",
        "THIRD_PARTY_NOTICES.md",
    ]
    if extra:
        assets.extend(extra)
    digests = {a: hashlib.sha256(a.encode("utf-8")).hexdigest() for a in assets}
    ordered = list(reversed(assets)) if reverse else assets
    lines = [f"{digests[a]}  {a}" for a in ordered]
    return "\n".join(lines) + "\n", digests


class TestGenerateManifests(unittest.TestCase):
    def test_python_311_syntax_compatibility(self) -> None:
        for script in ("generate-manifests.py", "check-elf-abi.py"):
            src = (PACKAGING_DIR / script).read_text(encoding="utf-8")
            ast.parse(src, filename=script, feature_version=(3, 11))

    def test_stable_release_generates_valid_ruby_json_and_winget_yaml(self) -> None:
        sums_text, digests = _synthetic_checksums()
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sums_path = root / "SHA256SUMS.txt"
            sums_path.write_text(sums_text, encoding="utf-8")
            out = root / "out"

            written = gen.generate(
                tag="v0.2.0",
                checksums_path=sums_path,
                out_dir=out,
                release_date="2026-12-04",
            )
            self.assertEqual(len(written), 5)

            # 1. Homebrew formula (persistent var/velvet/plugins preserves companion plugins across upgrades)
            formula = (out / "homebrew/Formula/velvet.rb").read_text(encoding="utf-8")
            self.assertIn("class Velvet < Formula", formula)
            self.assertIn('version "0.2.0"', formula)
            self.assertIn('license "AGPL-3.0-only"', formula)
            self.assertIn('bin.install "velvet-brain"', formula)
            self.assertIn('bin.install_symlink bin/"velvet-brain" => "velvet"', formula)
            self.assertIn('(pkgshare/"plugins").install Dir["plugins/*.component.wasm"]', formula)
            self.assertIn(
                'pkgshare.install "velvet.example.toml", "LICENSE", "LICENSE-MIT",\n'
                '                     "THIRD_PARTY_NOTICES.md"\n',
                formula,
            )
            self.assertIn('(var/"velvet/plugins").mkpath', formula)
            self.assertIn("service do", formula)
            self.assertIn('VELVET_PLUGINS_DIR:  var/"velvet/plugins"', formula)
            for asset in gen.HOMEBREW_REQUIRED_ASSETS:
                self.assertIn(f"/releases/download/v0.2.0/{asset}", formula)
                self.assertIn(f'sha256 "{digests[asset]}"', formula)
            if shutil.which("ruby"):
                res = subprocess.run(
                    ["ruby", "-c", str(out / "homebrew/Formula/velvet.rb")],
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(res.returncode, 0, msg=res.stderr)

            # 2. Scoop manifest (copies shipped plugins into persistent %LOCALAPPDATA%\Velvet\plugins)
            scoop_raw = (out / "scoop/bucket/velvet.json").read_text(encoding="utf-8")
            scoop = json.loads(scoop_raw)
            self.assertEqual(scoop["version"], "0.2.0")
            self.assertEqual(scoop["license"], "AGPL-3.0-only")
            self.assertEqual(
                scoop["architecture"]["64bit"]["url"],
                f"https://github.com/getvelvet/velvet/releases/download/v0.2.0/{gen.ASSET_WINDOWS_X64}",
            )
            self.assertEqual(scoop["architecture"]["64bit"]["hash"], digests[gen.ASSET_WINDOWS_X64])
            self.assertEqual(scoop["architecture"]["64bit"]["extract_dir"], gen.WINDOWS_EXTRACT_DIR)
            self.assertEqual(
                scoop["bin"],
                ["velvet-brain.exe", "velvet-brainw.exe", ["velvet-brain.exe", "velvet"]],
            )
            self.assertTrue(any("LOCALAPPDATA" in line for line in scoop["post_install"]))
            self.assertEqual(scoop["autoupdate"]["architecture"]["64bit"]["hash"]["url"], "$baseurl/SHA256SUMS.txt")
            self.assertNotIn("persist", scoop)

            # 3. WinGet multi-file manifests
            wg_dir = out / "winget/manifests/g/getvelvet/Velvet/0.2.0"
            ver_doc = yaml.safe_load((wg_dir / "getvelvet.Velvet.yaml").read_text(encoding="utf-8"))
            loc_doc = yaml.safe_load((wg_dir / "getvelvet.Velvet.locale.en-US.yaml").read_text(encoding="utf-8"))
            ins_doc = yaml.safe_load((wg_dir / "getvelvet.Velvet.installer.yaml").read_text(encoding="utf-8"))

            self.assertEqual(ver_doc["PackageIdentifier"], "getvelvet.Velvet")
            self.assertEqual(ver_doc["PackageVersion"], "0.2.0")
            self.assertEqual(ver_doc["ManifestType"], "version")
            self.assertEqual(ver_doc["ManifestVersion"], "1.28.0")

            self.assertEqual(loc_doc["PackageLocale"], "en-US")
            self.assertEqual(loc_doc["License"], "AGPL-3.0-only")
            self.assertEqual(loc_doc["LicenseUrl"], "https://github.com/getvelvet/velvet/blob/v0.2.0/LICENSE")
            self.assertEqual(loc_doc["ReleaseNotesUrl"], "https://github.com/getvelvet/velvet/releases/tag/v0.2.0")

            self.assertEqual(ins_doc["InstallerType"], "zip")
            self.assertEqual(ins_doc["NestedInstallerType"], "portable")
            self.assertEqual(ins_doc["Scope"], "user")
            self.assertEqual(ins_doc["ReleaseDate"], "2026-12-04")
            nested = ins_doc["NestedInstallerFiles"]
            self.assertEqual(
                nested,
                [
                    {
                        "RelativeFilePath": f"{gen.WINDOWS_EXTRACT_DIR}\\velvet-brain.exe",
                        "PortableCommandAlias": "velvet-brain",
                    },
                    {
                        "RelativeFilePath": f"{gen.WINDOWS_EXTRACT_DIR}\\velvet-brainw.exe",
                        "PortableCommandAlias": "velvet-brainw",
                    },
                ],
            )
            self.assertEqual(len({n["RelativeFilePath"].lower() for n in nested}), len(nested))
            self.assertEqual(len({n["PortableCommandAlias"].lower() for n in nested}), len(nested))

            self.assertEqual(len(ins_doc["Installers"]), 1)
            inst = ins_doc["Installers"][0]
            self.assertEqual(inst["Architecture"], "x64")
            self.assertEqual(
                inst["InstallerUrl"],
                f"https://github.com/getvelvet/velvet/releases/download/v0.2.0/{gen.ASSET_WINDOWS_X64}",
            )
            self.assertEqual(inst["InstallerSha256"], digests[gen.ASSET_WINDOWS_X64].upper())

    def test_prerelease_tag_and_omitted_release_date(self) -> None:
        sums_text, _ = _synthetic_checksums()
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sums_path = root / "SHA256SUMS.txt"
            sums_path.write_text(sums_text, encoding="utf-8")
            out = root / "out"
            gen.generate(tag="v1.0.0-rc.2", checksums_path=sums_path, out_dir=out)

            formula = (out / "homebrew/Formula/velvet.rb").read_text(encoding="utf-8")
            self.assertIn('version "1.0.0-rc.2"', formula)
            self.assertIn("/releases/download/v1.0.0-rc.2/", formula)

            scoop = json.loads((out / "scoop/bucket/velvet.json").read_text(encoding="utf-8"))
            self.assertEqual(scoop["version"], "1.0.0-rc.2")

            wg_dir = out / "winget/manifests/g/getvelvet/Velvet/1.0.0-rc.2"
            ins_doc = yaml.safe_load((wg_dir / "getvelvet.Velvet.installer.yaml").read_text(encoding="utf-8"))
            self.assertEqual(ins_doc["PackageVersion"], "1.0.0-rc.2")
            self.assertNotIn("ReleaseDate", ins_doc)

    def test_deterministic_across_checksum_row_ordering(self) -> None:
        sums_a, _ = _synthetic_checksums(reverse=False)
        sums_b, _ = _synthetic_checksums(reverse=True)
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "a.txt").write_text(sums_a, encoding="utf-8")
            (root / "b.txt").write_text(sums_b, encoding="utf-8")
            files_a = gen.generate(tag="v0.3.0", checksums_path=root / "a.txt", out_dir=root / "out_a")
            files_b = gen.generate(tag="v0.3.0", checksums_path=root / "b.txt", out_dir=root / "out_b")
            self.assertEqual([p.relative_to(root / "out_a") for p in files_a], [p.relative_to(root / "out_b") for p in files_b])
            for pa, pb in zip(files_a, files_b):
                self.assertEqual(pa.read_bytes(), pb.read_bytes())

    def test_rejects_bad_tags_dates_and_checksums(self) -> None:
        for bad_tag in ("0.2.0", "v01.2.0", "v1.2", "v1.2.3.4", "v1.2.3+build", "v1.2.3-rc.01", "v1.2.3-rc..1", "v1.2.3/../../x"):
            with self.assertRaises(ValueError, msg=bad_tag):
                gen.parse_tag(bad_tag)
            self.assertEqual(gen.main(["--tag", bad_tag, "--validate-tag"]), 1)

        self.assertEqual(gen.main(["--tag", "v0.2.0", "--validate-tag"]), 0)
        self.assertEqual(gen.main(["--tag", "v0.2.0-rc.1", "--validate-tag"]), 0)

        for bad_date in ("2026-13-01", "2026-2-4", "not-a-date"):
            with self.assertRaises(ValueError, msg=bad_date):
                gen.validate_release_date(bad_date)

        valid_hex = "a" * 64
        bad_payloads = [
            b"",
            f"{valid_hex}  ../escape.tar.gz\n".encode(),
            f"{valid_hex}  sub/dir.tar.gz\n".encode(),
            f"{valid_hex}  a.tar.gz\n{valid_hex}  A.tar.gz\n".encode(),
            f"short  {gen.ASSET_WINDOWS_X64}\n".encode(),
            f"{valid_hex}  {gen.ASSET_WINDOWS_X64}\x00\n".encode(),
        ]
        for payload in bad_payloads:
            with self.assertRaises(ValueError):
                gen.parse_checksums(payload)

    def test_missing_required_asset_fails(self) -> None:
        only_win = f"{'a' * 64}  {gen.ASSET_WINDOWS_X64}\n"
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sums = root / "SHA256SUMS.txt"
            sums.write_text(only_win, encoding="utf-8")
            with self.assertRaises(ValueError):
                gen.generate(tag="v0.2.0", checksums_path=sums, out_dir=root / "out", targets=("homebrew",))
            written = gen.generate(tag="v0.2.0", checksums_path=sums, out_dir=root / "out2", targets=("scoop", "winget"))
            self.assertEqual(len(written), 4)

    def test_semver_downgrade_guard_and_exit_code_2(self) -> None:
        sums_text, _ = _synthetic_checksums()
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            sums = root / "SHA256SUMS.txt"
            sums.write_text(sums_text, encoding="utf-8")
            existing = root / "velvet.rb"
            existing.write_text('class Velvet < Formula\n  version "0.2.0"\nend\n', encoding="utf-8")

            gen.verify_no_downgrade(existing, gen.parse_tag("v0.2.0"))
            gen.verify_no_downgrade(existing, gen.parse_tag("v0.2.1"))
            gen.verify_no_downgrade(existing, gen.parse_tag("v0.10.0"))

            with self.assertRaises(gen.DowngradeError):
                gen.verify_no_downgrade(existing, gen.parse_tag("v0.1.9"))
            with self.assertRaises(gen.DowngradeError):
                gen.verify_no_downgrade(existing, gen.parse_tag("v0.2.0-rc.1"))
            with self.assertRaises(gen.DowngradeError):
                gen.verify_no_downgrade(existing, gen.parse_tag("v0.3.0-rc.1"))

            rc = gen.main([
                "--tag", "v0.1.9",
                "--checksums", str(sums),
                "--out", str(root / "out"),
                "--targets", "homebrew",
                "--verify-no-downgrade", str(existing),
            ])
            self.assertEqual(rc, gen.EXIT_DOWNGRADE)

            rc_distinct = gen.main([
                "--tag", "v0.1.9",
                "--checksums", str(sums),
                "--out", str(root / "out_distinct"),
                "--targets", "homebrew",
                "--verify-no-downgrade", str(existing),
                "--downgrade-exit-code", str(gen.EXIT_DOWNGRADE_DISTINCT),
            ])
            self.assertEqual(rc_distinct, gen.EXIT_DOWNGRADE_DISTINCT)

            existing_scoop = root / "velvet.json"
            existing_scoop.write_text(json.dumps({"version": "0.3.0"}) + "\n", encoding="utf-8")
            gen.verify_no_downgrade(existing_scoop, gen.parse_tag("v0.3.0"))
            gen.verify_no_downgrade(existing_scoop, gen.parse_tag("v0.3.1"))
            gen.verify_no_downgrade(existing_scoop, gen.parse_tag("v0.10.0"))
            with self.assertRaises(gen.DowngradeError):
                gen.verify_no_downgrade(existing_scoop, gen.parse_tag("v0.2.9"))
            with self.assertRaises(gen.DowngradeError):
                gen.verify_no_downgrade(existing_scoop, gen.parse_tag("v0.4.0-rc.1"))
            rc_scoop = gen.main([
                "--tag", "v0.2.9",
                "--checksums", str(sums),
                "--out", str(root / "out_scoop"),
                "--targets", "scoop",
                "--verify-no-downgrade", str(existing_scoop),
            ])
            self.assertEqual(rc_scoop, gen.EXIT_DOWNGRADE)

            rc_scoop_distinct = gen.main([
                "--tag", "v0.2.9",
                "--checksums", str(sums),
                "--out", str(root / "out_scoop_distinct"),
                "--targets", "scoop",
                "--verify-no-downgrade", str(existing_scoop),
                "--downgrade-exit-code", str(gen.EXIT_DOWNGRADE_DISTINCT),
            ])
            self.assertEqual(rc_scoop_distinct, gen.EXIT_DOWNGRADE_DISTINCT)

            # Manual re-publication of v0.3.0 against an existing v0.3.0 Scoop manifest succeeds.
            rc_repub = gen.main([
                "--tag", "v0.3.0",
                "--checksums", str(sums),
                "--out", str(root / "out_scoop_repub"),
                "--targets", "scoop",
                "--verify-no-downgrade", str(existing_scoop),
                "--downgrade-exit-code", str(gen.EXIT_DOWNGRADE_DISTINCT),
            ])
            self.assertEqual(rc_repub, 0)

            # Argparse usage errors still exit 2 and never collide with --downgrade-exit-code 10.
            for bad_argv in (
                ["--tag", "v0.3.0", "--unknown-flag"],
                ["--tag", "v0.3.0", "--checksums", str(sums), "--out", str(root / "out_bad"), "--downgrade-exit-code", "2"],
                ["--tag", "v0.3.0", "--checksums", str(sums), "--out", str(root / "out_bad"), "--downgrade-exit-code", "0"],
                ["--tag", "v0.3.0", "--checksums", str(sums), "--out", str(root / "out_bad"), "--downgrade-exit-code", "126"],
            ):
                with self.assertRaises(SystemExit) as ctx:
                    gen.main(bad_argv)
                self.assertEqual(ctx.exception.code, 2)
                self.assertNotEqual(ctx.exception.code, gen.EXIT_DOWNGRADE_DISTINCT)

            bad_scoop = root / "bad.json"
            bad_scoop.write_text('{"name": "velvet"}\n', encoding="utf-8")
            with self.assertRaises(ValueError):
                gen.verify_no_downgrade(bad_scoop, gen.parse_tag("v0.3.0"))


class TestElfAbiCheck(unittest.TestCase):
    SAMPLE_GNU_X64_OK = """\
ELF Header:
  Class:                             ELF64
  Type:                              DYN (Position-Independent Executable file)
  Machine:                           Advanced Micro Devices X86-64
  Entry point address:               0x14200

Program Headers:
  LOAD           0x000000 0x0000000000000000 0x0000000000000000 0x1000 0x1000 R   0x1000
  INTERP         0x000318 0x0000000000000318 0x0000000000000318 0x00001c 0x00001c R   0x1
      [Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]

Dynamic section at offset 0x1000 contains 4 entries:
  0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
  0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
  0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]

Version needs section '.gnu.version_r' contains 2 entries:
  0x0000: Version: 1  File: libc.so.6  Cnt: 3
  0x0010:   Name: GLIBC_2.2.5  Flags: none  Version: 2
  0x0020:   Name: GLIBC_2.17  Flags: none  Version: 3
  0x0030:   Name: GLIBC_2.28  Flags: none  Version: 4
"""

    SAMPLE_GNU_ARM64_OK = """\
ELF Header:
  Class:                             ELF64
  Type:                              DYN (Position-Independent Executable file)
  Machine:                           AArch64
  Entry point address:               0x14200

Program Headers:
  LOAD           0x000000 0x0000000000000000 0x0000000000000000 0x1000 0x1000 R   0x1000
  INTERP         0x000318 0x0000000000000318 0x0000000000000318 0x00001b 0x00001b R   0x1
      [Requesting program interpreter: /lib/ld-linux-aarch64.so.1]

Dynamic section at offset 0x1000 contains 2 entries:
  0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]

Version needs section '.gnu.version_r' contains 1 entries:
  0x0000: Version: 1  File: libc.so.6  Cnt: 2
  0x0010:   Name: GLIBC_2.17  Flags: none  Version: 2
  0x0020:   Name: GLIBC_2.28  Flags: none  Version: 3
"""

    SAMPLE_MUSL_STATIC_OK = """\
ELF Header:
  Class:                             ELF64
  Type:                              EXEC (Executable file)
  Machine:                           Advanced Micro Devices X86-64
  Entry point address:               0x401000

Program Headers:
  LOAD           0x000000 0x0000000000400000 0x0000000000400000 0x1000 0x1000 R   0x1000

There is no dynamic section in this file.

No version information found in this file.
"""

    def test_gnu_x64_and_arm64_pass_2_28(self) -> None:
        rep_x64 = elf.parse_readelf(self.SAMPLE_GNU_X64_OK)
        elf.verify_elf(rep_x64, target="x86_64-unknown-linux-gnu", max_glibc="2.28")
        self.assertEqual(rep_x64.max_glibc, (2, 28, 0))

        rep_arm = elf.parse_readelf(self.SAMPLE_GNU_ARM64_OK)
        elf.verify_elf(rep_arm, target="aarch64-unknown-linux-gnu", max_glibc="2.28")
        self.assertEqual(rep_arm.max_glibc, (2, 28, 0))

    def test_gnu_rejects_higher_glibc_special_symbols_rpath_extra_needed_and_cpp(self) -> None:
        too_new = self.SAMPLE_GNU_X64_OK + "  0x0040:   Name: GLIBC_2.34  Flags: none  Version: 5\n"
        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(too_new), target="x86_64-unknown-linux-gnu", max_glibc="2.28")

        for special in ("GLIBC_PRIVATE", "GLIBC_ABI_DT_RELR"):
            bad = self.SAMPLE_GNU_X64_OK + f"  0x0040:   Name: {special}  Flags: none  Version: 5\n"
            with self.assertRaises(ValueError, msg=special):
                elf.verify_elf(elf.parse_readelf(bad), target="x86_64-unknown-linux-gnu", max_glibc="2.28")

        with_ssl = self.SAMPLE_GNU_X64_OK.replace(
            "Shared library: [libc.so.6]",
            "Shared library: [libc.so.6]\n  0x0000000000000001 (NEEDED)             Shared library: [libssl.so.3]",
        )
        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(with_ssl), target="x86_64-unknown-linux-gnu", max_glibc="2.28")

        with_cpp = self.SAMPLE_GNU_X64_OK + "  0x0040:   Name: GLIBCXX_3.4.30  Flags: none  Version: 5\n"
        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(with_cpp), target="x86_64-unknown-linux-gnu", max_glibc="2.28")

        with_runpath = self.SAMPLE_GNU_X64_OK.replace(
            "Shared library: [libc.so.6]",
            "Shared library: [libc.so.6]\n  0x000000000000001d (RUNPATH)            Library runpath: [/tmp/build]",
        )
        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(with_runpath), target="x86_64-unknown-linux-gnu", max_glibc="2.28")

        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(self.SAMPLE_GNU_X64_OK), target="aarch64-unknown-linux-gnu", max_glibc="2.28")

    def test_static_musl_and_relocatable_rejection(self) -> None:
        rep = elf.parse_readelf(self.SAMPLE_MUSL_STATIC_OK)
        elf.verify_elf(rep, target="x86_64-unknown-linux-musl", static_musl=True)

        # Dynamic binary must fail static musl check.
        rep_dyn = elf.parse_readelf(self.SAMPLE_GNU_X64_OK)
        with self.assertRaises(ValueError):
            elf.verify_elf(rep_dyn, target="x86_64-unknown-linux-musl", static_musl=True)

        # Relocatable object file (REL, entry 0x0) must fail static check.
        rel_obj = self.SAMPLE_MUSL_STATIC_OK.replace(
            "EXEC (Executable file)", "REL (Relocatable file)"
        ).replace("0x401000", "0x0")
        with self.assertRaises(ValueError):
            elf.verify_elf(elf.parse_readelf(rel_obj), target="x86_64-unknown-linux-musl", static_musl=True)

    def test_macos_entitlements_plist_is_minimal(self) -> None:
        plist_path = PACKAGING_DIR / "macos/entitlements.plist"
        data = plistlib.loads(plist_path.read_bytes())
        self.assertEqual(
            data,
            {"com.apple.security.cs.allow-unsigned-executable-memory": True},
        )


class TestStageWebTv(unittest.TestCase):
    """scripts/stage-web-tv.py on a copy of the checkout. The real cores need a Zig build, so these are stand-ins."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name) / "velvet"
        repo = PACKAGING_DIR.parent
        for name in ("client-tv/web-shell", "client-tv/webos", "docs/legal"):
            shutil.copytree(repo / name, self.root / name, ignore=shutil.ignore_patterns("tests", "dist", "wasm"))
        (self.root / "scripts").mkdir()
        for name in ("LICENSE", "scripts/stage-web-tv.py"):
            shutil.copyfile(repo / name, self.root / name)
        self._write_cores("client-tv/web-shell/wasm", b"built")

    def _write_cores(self, directory: str, data: bytes) -> None:
        (self.root / directory).mkdir()
        for name in ("velvet_core.wasm", "velvet_core_simd.wasm"):
            (self.root / directory / name).write_bytes(data)

    def _stage(self, out: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(self.root / "scripts/stage-web-tv.py"), "--platform", "webos", "--out", str(self.root / out)],
            capture_output=True, text=True, check=False,
        )

    def test_cores_left_by_an_older_checkout_are_neither_in_the_way_nor_shipped(self) -> None:
        self._write_cores("client-tv/webos/wasm", b"stale")
        result = self._stage("app")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.root / "app/wasm/velvet_core.wasm").read_bytes(), b"built")

    def test_any_other_stray_entry_is_still_refused(self) -> None:
        (self.root / "client-tv/webos/notes").mkdir()
        result = self._stage("app")
        self.assertEqual(result.returncode, 1)
        self.assertIn("unexpected entry client-tv/webos/notes", result.stderr)



class TestMachoAbiStep(unittest.TestCase):
    """Runs release.yml's own brain-macos step against a stub `otool`."""

    SYSTEM = ("/System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation", "/usr/lib/libSystem.B.dylib")

    def _run(self, dylibs: tuple[str, ...] = SYSTEM, minos: str = "11.0", extra: str = "") -> subprocess.CompletedProcess[str]:
        workflow = yaml.safe_load((PACKAGING_DIR.parent / ".github/workflows/release.yml").read_text(encoding="utf-8"))
        job = workflow["jobs"]["brain-macos"]
        step = next(s for s in job["steps"] if s.get("name", "").startswith("Verify Mach-O ABI"))
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "libraries").write_text(
                "bin:\n" + "".join(f"\t{d} (compatibility version 1.0.0, current version 1.0.0)\n" for d in dylibs),
                encoding="utf-8",
            )
            (root / "commands").write_text(
                "bin:\nLoad command 0\n      cmd LC_SEGMENT_64\nLoad command 1\n      cmd LC_BUILD_VERSION\n"
                f" platform 1\n    minos {minos}\n      sdk 27.3\n{extra}",
                encoding="utf-8",
            )
            otool = root / "otool"
            otool.write_text('#!/bin/sh\ncase "$1" in -L) f=libraries ;; -l) f=commands ;; esac\ncat "${0%/*}/$f"\n', encoding="utf-8")
            otool.chmod(0o755)
            env = {**os.environ, **job["env"], "PATH": f"{root}{os.pathsep}{os.environ['PATH']}"}
            return subprocess.run(["bash", "-c", step["run"]], cwd=root, env=env, capture_output=True, text=True)

    def test_accepts_system_libraries_at_or_below_the_ceiling(self) -> None:
        for minos in ("11.0", "11.0.0", "10.15", "10.15.7"):
            with self.subTest(minos):
                res = self._run(minos=minos)
                self.assertEqual(res.returncode, 0, msg=res.stderr)
                self.assertEqual(res.stdout.count(f"minos {minos}"), 2)

    def test_rejects_bad_linkage_and_versions(self) -> None:
        rpath = "Load command 2\n          cmd LC_RPATH\n         path /tmp (offset 12)\n"
        cases = [
            ({"dylibs": (*self.SYSTEM, lib)}, "system dylibs only")
            for lib in ("/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib", "/usr/local/lib/libz.dylib", "@rpath/libfoo.dylib", "/usr/lib/../local/lib/libz.dylib")
        ]
        cases += [({"dylibs": ()}, "system dylibs only"), ({"extra": rpath}, "LC_RPATH")]
        cases += [({"minos": v}, "newer than 11.0") for v in ("11.0.1", "11.1", "12.0", "26.0")]
        cases += [({"minos": v}, "invalid macOS version") for v in ("n/a", "11.", "11.0.x", "11.0.0.1")]
        for kwargs, message in cases:
            with self.subTest(**kwargs):
                res = self._run(**kwargs)
                self.assertEqual(res.returncode, 1, msg=res.stdout)
                self.assertIn(message, res.stderr)


if __name__ == "__main__":
    unittest.main()
