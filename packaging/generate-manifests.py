#!/usr/bin/env python3
"""Deterministic release manifest generator for Velvet Brain.

Reads a canonical release tag and release-level SHA256SUMS.txt and writes:
  - Homebrew formula:       <out>/homebrew/Formula/velvet.rb
  - Scoop manifest:         <out>/scoop/bucket/velvet.json
  - WinGet v1.28 manifests: <out>/winget/manifests/<first>/<owner>/<pkg>/<ver>/

Design invariants:
  - Zero third-party Python dependencies (stdlib only; Python 3.10+ compatible).
  - Byte-deterministic UTF-8/LF output independent of SHA256SUMS.txt ordering.
  - Strict SHA256SUMS.txt validation (rejects malformed lines, duplicates,
    case collisions, path separators, NULs, and missing required assets).
  - Proper SemVer 2.0.0 parsing and optional downgrade protection for tap bumps
    (exits with code 2 by default, or --downgrade-exit-code 3..125 such as 10 to
    separate downgrade skips from argparse usage exit code 2).
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import pathlib
import re
import sys
from dataclasses import dataclass

DEFAULT_REPO = "getvelvet/velvet"
HOMEPAGE = "https://getvelvet.tv"
DESCRIPTION = "Headless media streaming brain with Wasm providers and optical-aware ranking"
LICENSE_SPDX = "AGPL-3.0-only"
WINGET_MANIFEST_VERSION = "1.28.0"

EXIT_DOWNGRADE = 2
EXIT_DOWNGRADE_DISTINCT = 10

MAX_CHECKSUMS_BYTES = 64 * 1024
MAX_CHECKSUMS_LINES = 256

ASSET_DARWIN_ARM64 = "velvet-brain-aarch64-apple-darwin.tar.gz"
ASSET_DARWIN_X64 = "velvet-brain-x86_64-apple-darwin.tar.gz"
ASSET_LINUX_ARM64 = "velvet-brain-aarch64-unknown-linux-gnu.tar.gz"
ASSET_LINUX_X64 = "velvet-brain-x86_64-unknown-linux-gnu.tar.gz"
ASSET_WINDOWS_X64 = "velvet-brain-x86_64-pc-windows-msvc.zip"
WINDOWS_EXTRACT_DIR = "velvet-brain-x86_64-pc-windows-msvc"

HOMEBREW_REQUIRED_ASSETS = (
    ASSET_DARWIN_ARM64,
    ASSET_DARWIN_X64,
    ASSET_LINUX_ARM64,
    ASSET_LINUX_X64,
)
WINDOWS_REQUIRED_ASSETS = (ASSET_WINDOWS_X64,)
ALL_TARGETS = ("homebrew", "scoop", "winget")

CANONICAL_TAG_PATTERN = (
    r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(-((0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
    r"(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?$"
)
_TAG_RE = re.compile(CANONICAL_TAG_PATTERN)
_REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
_CHECKSUM_LINE_RE = re.compile(r"^([0-9a-fA-F]{64}) [ *]([^\s/\\]+)$")
_FORMULA_VERSION_RE = re.compile(r'^\s*version\s+"([^"]+)"\s*$', re.M)


class DowngradeError(ValueError):
    """Raised when a target tag would downgrade or prerelease-replace an existing manifest."""


@dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    pre: tuple[str, ...]

    @property
    def version(self) -> str:
        base = f"{self.major}.{self.minor}.{self.patch}"
        return f"{base}-{'.'.join(self.pre)}" if self.pre else base

    @property
    def tag(self) -> str:
        return f"v{self.version}"

    @property
    def is_prerelease(self) -> bool:
        return bool(self.pre)


def parse_tag(raw: str) -> SemVer:
    tag = raw.strip()
    m = _TAG_RE.match(tag)
    if not m:
        raise ValueError(
            f"invalid release tag {raw!r}: expected canonical vMAJOR.MINOR.PATCH[-prerelease]"
        )
    pre_raw = m.group(5)
    pre = tuple(pre_raw.split(".")) if pre_raw else ()
    return SemVer(
        major=int(m.group(1)),
        minor=int(m.group(2)),
        patch=int(m.group(3)),
        pre=pre,
    )


def compare_semver(a: SemVer, b: SemVer) -> int:
    """Return -1 if a < b, 0 if a == b, 1 if a > b per SemVer 2.0.0."""
    core_a = (a.major, a.minor, a.patch)
    core_b = (b.major, b.minor, b.patch)
    if core_a != core_b:
        return -1 if core_a < core_b else 1
    if not a.pre and not b.pre:
        return 0
    if not a.pre:
        return 1
    if not b.pre:
        return -1
    for id_a, id_b in zip(a.pre, b.pre):
        if id_a == id_b:
            continue
        num_a = id_a.isdigit()
        num_b = id_b.isdigit()
        if num_a and num_b:
            return -1 if int(id_a) < int(id_b) else 1
        if num_a != num_b:
            return -1 if num_a else 1
        return -1 if id_a < id_b else 1
    if len(a.pre) != len(b.pre):
        return -1 if len(a.pre) < len(b.pre) else 1
    return 0


def parse_checksums(raw_bytes: bytes) -> dict[str, str]:
    """Strictly parse SHA256SUMS.txt into {asset_name: lowercase_sha256}."""
    if len(raw_bytes) > MAX_CHECKSUMS_BYTES:
        raise ValueError(f"SHA256SUMS.txt exceeds {MAX_CHECKSUMS_BYTES} bytes")
    if b"\x00" in raw_bytes:
        raise ValueError("SHA256SUMS.txt contains NUL bytes")
    try:
        text = raw_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("SHA256SUMS.txt must be valid UTF-8") from exc

    sums: dict[str, str] = {}
    seen_lower: dict[str, str] = {}
    non_empty = 0
    for lineno, line in enumerate(text.splitlines(), start=1):
        if not line.strip():
            continue
        non_empty += 1
        if non_empty > MAX_CHECKSUMS_LINES:
            raise ValueError(f"SHA256SUMS.txt exceeds {MAX_CHECKSUMS_LINES} entries")
        m = _CHECKSUM_LINE_RE.match(line)
        if not m:
            raise ValueError(f"malformed SHA256SUMS.txt line {lineno}: {line!r}")
        digest = m.group(1).lower()
        name = m.group(2)
        if name in {".", ".."} or ".." in name or ":" in name:
            raise ValueError(f"unsafe filename in SHA256SUMS.txt line {lineno}: {name!r}")
        key = name.lower()
        if key in seen_lower:
            raise ValueError(
                f"duplicate or case-colliding asset in SHA256SUMS.txt: {name!r} vs {seen_lower[key]!r}"
            )
        seen_lower[key] = name
        sums[name] = digest

    if not sums:
        raise ValueError("SHA256SUMS.txt is empty")
    return sums


def validate_repo(repo: str) -> tuple[str, str]:
    if not _REPO_RE.match(repo):
        raise ValueError(f"invalid GitHub repo {repo!r}: expected OWNER/NAME")
    owner, name = repo.split("/", 1)
    return owner, name


def validate_release_date(raw: str | None) -> str | None:
    if raw is None or raw == "":
        return None
    try:
        parsed = dt.date.fromisoformat(raw)
    except ValueError as exc:
        raise ValueError(f"invalid --release-date {raw!r}: expected YYYY-MM-DD") from exc
    if parsed.isoformat() != raw:
        raise ValueError(f"non-canonical --release-date {raw!r}: expected {parsed.isoformat()}")
    return raw


def _require_assets(sums: dict[str, str], required: tuple[str, ...]) -> None:
    missing = [asset for asset in required if asset not in sums]
    if missing:
        raise ValueError(f"SHA256SUMS.txt missing required release asset(s): {', '.join(missing)}")


def _download_url(repo: str, tag: str, asset: str) -> str:
    return f"https://github.com/{repo}/releases/download/{tag}/{asset}"


def _ruby_str(value: str) -> str:
    return json.dumps(value)


def _yaml_str(value: str) -> str:
    return json.dumps(value)


def render_homebrew_formula(sv: SemVer, sums: dict[str, str], repo: str) -> str:
    _require_assets(sums, HOMEBREW_REQUIRED_ASSETS)
    mac_arm_url = _download_url(repo, sv.tag, ASSET_DARWIN_ARM64)
    mac_arm_sha = sums[ASSET_DARWIN_ARM64]
    mac_x64_url = _download_url(repo, sv.tag, ASSET_DARWIN_X64)
    mac_x64_sha = sums[ASSET_DARWIN_X64]
    lin_arm_url = _download_url(repo, sv.tag, ASSET_LINUX_ARM64)
    lin_arm_sha = sums[ASSET_LINUX_ARM64]
    lin_x64_url = _download_url(repo, sv.tag, ASSET_LINUX_X64)
    lin_x64_sha = sums[ASSET_LINUX_X64]
    latest_url = f"https://github.com/{repo}/releases/latest"

    return (
        "# typed: false\n"
        "# frozen_string_literal: true\n"
        "\n"
        "# Generated by packaging/generate-manifests.py from release SHA256SUMS.txt.\n"
        "class Velvet < Formula\n"
        f"  desc {_ruby_str(DESCRIPTION)}\n"
        f"  homepage {_ruby_str(HOMEPAGE)}\n"
        f"  version {_ruby_str(sv.version)}\n"
        f"  license {_ruby_str(LICENSE_SPDX)}\n"
        "\n"
        "  livecheck do\n"
        f"    url {_ruby_str(latest_url)}\n"
        "    strategy :github_latest\n"
        "    regex(/^v(\\d+\\.\\d+\\.\\d+)$/i)\n"
        "  end\n"
        "\n"
        "  on_macos do\n"
        "    on_arm do\n"
        f"      url {_ruby_str(mac_arm_url)}\n"
        f"      sha256 {_ruby_str(mac_arm_sha)}\n"
        "    end\n"
        "\n"
        "    on_intel do\n"
        f"      url {_ruby_str(mac_x64_url)}\n"
        f"      sha256 {_ruby_str(mac_x64_sha)}\n"
        "    end\n"
        "  end\n"
        "\n"
        "  on_linux do\n"
        "    on_arm do\n"
        f"      url {_ruby_str(lin_arm_url)}\n"
        f"      sha256 {_ruby_str(lin_arm_sha)}\n"
        "    end\n"
        "\n"
        "    on_intel do\n"
        f"      url {_ruby_str(lin_x64_url)}\n"
        f"      sha256 {_ruby_str(lin_x64_sha)}\n"
        "    end\n"
        "  end\n"
        "\n"
        "  def install\n"
        '    bin.install "velvet-brain"\n'
        '    bin.install_symlink bin/"velvet-brain" => "velvet"\n'
        '    (pkgshare/"plugins").install Dir["plugins/*.component.wasm"]\n'
        '    pkgshare.install "velvet.example.toml", "LICENSE", "LICENSE-MIT",\n'
        '                     "THIRD_PARTY_NOTICES.md", "GOOSE-LICENSE"\n'
        "  end\n"
        "\n"
        "  def post_install\n"
        '    (etc/"velvet").mkpath\n'
        '    (var/"velvet/data").mkpath\n'
        '    (var/"velvet/plugins").mkpath\n'
        '    (var/"log").mkpath\n'
        "    # Refresh only shipped core plugins in persistent var/velvet/plugins so\n"
        "    # user-installed companion plugins survive `brew upgrade` and `brew cleanup`.\n"
        '    Dir[pkgshare/"plugins/*.component.wasm"].each do |plugin|\n'
        '      cp plugin, var/"velvet/plugins"/File.basename(plugin)\n'
        "    end\n"
        "  end\n"
        "\n"
        "  service do\n"
        '    run [opt_bin/"velvet-brain", "serve", "--config", etc/"velvet/velvet.toml"]\n'
        '    environment_variables VELVET_DATA_DIR:     var/"velvet/data",\n'
        '                          VELVET_PLUGINS_DIR:  var/"velvet/plugins",\n'
        '                          VELVET_SECRETS_PATH: etc/"velvet/secrets.toml",\n'
        "                          PATH:                std_service_path_env\n"
        '    working_dir var/"velvet"\n'
        '    log_path var/"log/velvet.log"\n'
        '    error_log_path var/"log/velvet.err.log"\n'
        "    keep_alive true\n"
        "  end\n"
        "\n"
        "  def caveats\n"
        "    <<~EOS\n"
        "      Initialize configuration before starting the Homebrew service:\n"
        '        velvet-brain init --config "#{etc}/velvet/velvet.toml"\n'
        "        brew services start velvet\n"
        "\n"
        "      When running CLI commands against the Homebrew-managed service, point\n"
        "      them at the same config, data, and plugin directories:\n"
        '        VELVET_DATA_DIR="#{var}/velvet/data" VELVET_PLUGINS_DIR="#{var}/velvet/plugins" \\\n'
        '          velvet-brain doctor --config "#{etc}/velvet/velvet.toml"\n'
        '        VELVET_DATA_DIR="#{var}/velvet/data" VELVET_PLUGINS_DIR="#{var}/velvet/plugins" \\\n'
        '          velvet-brain setup-url --config "#{etc}/velvet/velvet.toml"\n'
        "\n"
        "      Persistent plugin directory (core plugins refresh on upgrade; companion plugins stay intact):\n"
        "        #{var}/velvet/plugins\n"
        "\n"
        "      Upgrade via Homebrew (`brew upgrade velvet`) rather than `velvet-brain update`.\n"
        "    EOS\n"
        "  end\n"
        "\n"
        "  test do\n"
        '    assert_match "velvet-brain #{version}", shell_output("#{bin}/velvet-brain --version")\n'
        '    assert_predicate opt_pkgshare/"plugins/tmdb.component.wasm", :exist?\n'
        "  end\n"
        "end\n"
    )


def render_scoop_manifest(sv: SemVer, sums: dict[str, str], repo: str) -> str:
    _require_assets(sums, WINDOWS_REQUIRED_ASSETS)
    manifest = {
        "version": sv.version,
        "description": DESCRIPTION,
        "homepage": HOMEPAGE,
        "license": LICENSE_SPDX,
        "architecture": {
            "64bit": {
                "url": _download_url(repo, sv.tag, ASSET_WINDOWS_X64),
                "hash": sums[ASSET_WINDOWS_X64],
                "extract_dir": WINDOWS_EXTRACT_DIR,
            }
        },
        "bin": [
            "velvet-brain.exe",
            "velvet-brainw.exe",
            ["velvet-brain.exe", "velvet"],
        ],
        "post_install": [
            "$dst = Join-Path $env:LOCALAPPDATA 'Velvet\\plugins'",
            "New-Item -ItemType Directory -Force -Path $dst | Out-Null",
            "Get-ChildItem -LiteralPath \"$dir\\plugins\" -Filter '*.component.wasm' -File | Copy-Item -Destination $dst -Force",
        ],
        "checkver": {
            "github": f"https://github.com/{repo}",
        },
        "autoupdate": {
            "architecture": {
                "64bit": {
                    "url": f"https://github.com/{repo}/releases/download/v$version/{ASSET_WINDOWS_X64}",
                    "hash": {
                        "url": "$baseurl/SHA256SUMS.txt",
                    },
                }
            }
        },
        "notes": [
            "Core Wasm plugins were copied into %LOCALAPPDATA%\\Velvet\\plugins (companion plugins in that folder are preserved across upgrades).",
            "Initialize Velvet config before starting: velvet-brain init",
            "Upgrade via Scoop (`scoop update velvet`) rather than `velvet-brain update`.",
        ],
    }
    return json.dumps(manifest, indent=2) + "\n"


def render_winget_manifests(
    sv: SemVer,
    sums: dict[str, str],
    repo: str,
    release_date: str | None,
) -> dict[str, str]:
    _require_assets(sums, WINDOWS_REQUIRED_ASSETS)
    owner, _ = validate_repo(repo)
    pkg_id = f"{owner}.Velvet"
    win_url = _download_url(repo, sv.tag, ASSET_WINDOWS_X64)
    win_sha_upper = sums[ASSET_WINDOWS_X64].upper()
    publisher_url = f"https://github.com/{owner}"
    support_url = f"https://github.com/{repo}/issues"
    license_url = f"https://github.com/{repo}/blob/{sv.tag}/LICENSE"
    release_notes_url = f"https://github.com/{repo}/releases/tag/{sv.tag}"
    brain_rel = WINDOWS_EXTRACT_DIR + "\\velvet-brain.exe"
    brainw_rel = WINDOWS_EXTRACT_DIR + "\\velvet-brainw.exe"

    version_yaml = (
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.{WINGET_MANIFEST_VERSION}.schema.json\n"
        f"PackageIdentifier: {_yaml_str(pkg_id)}\n"
        f"PackageVersion: {_yaml_str(sv.version)}\n"
        'DefaultLocale: "en-US"\n'
        'ManifestType: "version"\n'
        f"ManifestVersion: {_yaml_str(WINGET_MANIFEST_VERSION)}\n"
    )

    install_notes = (
        "Run `velvet-brain init` to create %APPDATA%\\Velvet\\velvet.toml. "
        "Copy bundled core `plugins\\*.component.wasm` files from the WinGet package directory "
        "into %LOCALAPPDATA%\\Velvet\\plugins (the default persistent plugin folder) so "
        "user-installed companion plugins survive `winget upgrade`."
    )
    locale_yaml = (
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.{WINGET_MANIFEST_VERSION}.schema.json\n"
        f"PackageIdentifier: {_yaml_str(pkg_id)}\n"
        f"PackageVersion: {_yaml_str(sv.version)}\n"
        'PackageLocale: "en-US"\n'
        f"Publisher: {_yaml_str(owner)}\n"
        f"PublisherUrl: {_yaml_str(publisher_url)}\n"
        f"PublisherSupportUrl: {_yaml_str(support_url)}\n"
        'PackageName: "Velvet"\n'
        f"PackageUrl: {_yaml_str(HOMEPAGE)}\n"
        f"License: {_yaml_str(LICENSE_SPDX)}\n"
        f"LicenseUrl: {_yaml_str(license_url)}\n"
        f"ShortDescription: {_yaml_str(DESCRIPTION)}\n"
        "Tags:\n"
        '  - "media"\n'
        '  - "streaming"\n'
        '  - "self-hosted"\n'
        '  - "wasm"\n'
        f"ReleaseNotesUrl: {_yaml_str(release_notes_url)}\n"
        f"InstallationNotes: {_yaml_str(install_notes)}\n"
        'ManifestType: "defaultLocale"\n'
        f"ManifestVersion: {_yaml_str(WINGET_MANIFEST_VERSION)}\n"
    )

    release_date_line = f"ReleaseDate: {_yaml_str(release_date)}\n" if release_date else ""
    installer_yaml = (
        f"# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.{WINGET_MANIFEST_VERSION}.schema.json\n"
        f"PackageIdentifier: {_yaml_str(pkg_id)}\n"
        f"PackageVersion: {_yaml_str(sv.version)}\n"
        'InstallerType: "zip"\n'
        'NestedInstallerType: "portable"\n'
        "NestedInstallerFiles:\n"
        f"  - RelativeFilePath: {_yaml_str(brain_rel)}\n"
        '    PortableCommandAlias: "velvet-brain"\n'
        f"  - RelativeFilePath: {_yaml_str(brainw_rel)}\n"
        '    PortableCommandAlias: "velvet-brainw"\n'
        'Scope: "user"\n'
        'UpgradeBehavior: "install"\n'
        f"{release_date_line}"
        "Installers:\n"
        '  - Architecture: "x64"\n'
        f"    InstallerUrl: {_yaml_str(win_url)}\n"
        f"    InstallerSha256: {_yaml_str(win_sha_upper)}\n"
        'ManifestType: "installer"\n'
        f"ManifestVersion: {_yaml_str(WINGET_MANIFEST_VERSION)}\n"
    )

    return {
        f"{pkg_id}.yaml": version_yaml,
        f"{pkg_id}.locale.en-US.yaml": locale_yaml,
        f"{pkg_id}.installer.yaml": installer_yaml,
    }


def verify_no_downgrade(existing_manifest: pathlib.Path, target_sv: SemVer) -> None:
    """Refuse to downgrade an existing Homebrew formula or Scoop manifest, or replace stable with prerelease."""
    if not existing_manifest.exists():
        return
    text = existing_manifest.read_text(encoding="utf-8")
    if existing_manifest.suffix.lower() == ".json":
        try:
            payload = json.loads(text)
        except json.JSONDecodeError as exc:
            raise ValueError(f"could not parse existing JSON manifest {existing_manifest}: {exc}") from exc
        if not isinstance(payload, dict) or not isinstance(payload.get("version"), str):
            raise ValueError(f"could not parse existing version from {existing_manifest}")
        raw_version = payload["version"]
    else:
        m = _FORMULA_VERSION_RE.search(text)
        if not m:
            raise ValueError(f"could not parse existing version from {existing_manifest}")
        raw_version = m.group(1)
    current_sv = parse_tag(f"v{raw_version}")
    if not current_sv.is_prerelease and target_sv.is_prerelease:
        raise DowngradeError(
            f"refusing to replace stable manifest version {current_sv.version} "
            f"with prerelease {target_sv.version}"
        )
    if compare_semver(target_sv, current_sv) < 0:
        raise DowngradeError(
            f"refusing to downgrade manifest version from {current_sv.version} to {target_sv.version}"
        )


def _write_lf(path: pathlib.Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content.encode("utf-8"))


def generate(
    *,
    tag: str,
    checksums_path: pathlib.Path,
    out_dir: pathlib.Path,
    repo: str = DEFAULT_REPO,
    release_date: str | None = None,
    targets: tuple[str, ...] = ALL_TARGETS,
    existing_formula: pathlib.Path | None = None,
) -> list[pathlib.Path]:
    sv = parse_tag(tag)
    owner, _ = validate_repo(repo)
    date_str = validate_release_date(release_date)
    sums = parse_checksums(checksums_path.read_bytes())

    unknown = [t for t in targets if t not in ALL_TARGETS]
    if unknown:
        raise ValueError(f"unknown target(s): {', '.join(unknown)}")
    if not targets:
        raise ValueError("at least one target must be selected")

    if existing_formula is not None:
        verify_no_downgrade(existing_formula, sv)

    written: list[pathlib.Path] = []
    if "homebrew" in targets:
        formula_path = out_dir / "homebrew" / "Formula" / "velvet.rb"
        _write_lf(formula_path, render_homebrew_formula(sv, sums, repo))
        written.append(formula_path)

    if "scoop" in targets:
        scoop_path = out_dir / "scoop" / "bucket" / "velvet.json"
        _write_lf(scoop_path, render_scoop_manifest(sv, sums, repo))
        written.append(scoop_path)

    if "winget" in targets:
        bucket_char = owner[0].lower()
        winget_dir = out_dir / "winget" / "manifests" / bucket_char / owner / "Velvet" / sv.version
        for filename, content in render_winget_manifests(sv, sums, repo, date_str).items():
            dest = winget_dir / filename
            _write_lf(dest, content)
            written.append(dest)

    return written


def _parse_downgrade_exit_code(raw: str) -> int:
    try:
        code = int(raw)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"invalid integer exit code: {raw!r}") from exc
    if not (3 <= code <= 125):
        raise argparse.ArgumentTypeError(
            "downgrade exit code must be between 3 and 125 (avoiding 0, 1, and argparse exit 2)"
        )
    return code


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(
        description="Generate deterministic Homebrew, Scoop, and WinGet manifests from SHA256SUMS.txt."
    )
    ap.add_argument("--tag", required=True, help="Release tag (e.g. v0.2.0 or v0.2.0-rc.1)")
    ap.add_argument("--checksums", type=pathlib.Path, help="Path to SHA256SUMS.txt")
    ap.add_argument("--out", type=pathlib.Path, help="Output directory")
    ap.add_argument("--validate-tag", action="store_true", help="Validate --tag only and exit")
    ap.add_argument("--repo", default=DEFAULT_REPO, help=f"GitHub owner/repo (default: {DEFAULT_REPO})")
    ap.add_argument(
        "--release-date",
        default=None,
        help="Optional authoritative UTC release date (YYYY-MM-DD) for WinGet ReleaseDate",
    )
    ap.add_argument(
        "--targets",
        default=",".join(ALL_TARGETS),
        help="Comma-separated subset of: homebrew,scoop,winget",
    )
    ap.add_argument(
        "--verify-no-downgrade",
        type=pathlib.Path,
        default=None,
        help=(
            "Existing Homebrew Formula/velvet.rb or Scoop bucket/velvet.json path; "
            "exit with --downgrade-exit-code (default: 2) if --tag would downgrade it"
        ),
    )
    ap.add_argument(
        "--downgrade-exit-code",
        type=_parse_downgrade_exit_code,
        default=EXIT_DOWNGRADE,
        help=(
            "Exit code for --verify-no-downgrade skips "
            "(default: 2 for legacy callers; pass 3..125 such as 10 to separate from argparse exit 2)"
        ),
    )
    args = ap.parse_args(argv)
    if args.validate_tag:
        try:
            sv = parse_tag(args.tag)
        except ValueError as exc:
            print(f"error: {exc}", file=sys.stderr)
            return 1
        print(sv.version)
        return 0

    if args.checksums is None or args.out is None:
        ap.error("--checksums and --out are required unless --validate-tag is set")

    targets = tuple(t.strip() for t in args.targets.split(",") if t.strip())
    try:
        written = generate(
            tag=args.tag,
            checksums_path=args.checksums,
            out_dir=args.out,
            repo=args.repo,
            release_date=args.release_date,
            targets=targets,
            existing_formula=args.verify_no_downgrade,
        )
    except DowngradeError as exc:
        print(f"downgrade: {exc}", file=sys.stderr)
        return args.downgrade_exit_code
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    for p in written:
        print(f"  [ok] wrote {p}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
