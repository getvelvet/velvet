#!/usr/bin/env python3
"""ELF ABI & linkage verifier for Linux release binaries.

Verifies `readelf -W -h -l -d -V` output so release binaries never silently
regress their glibc ceiling, executable type, architecture, interpreter,
allowed base-system DT_NEEDED libraries, RPATH, or static musl linkage.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import re
import subprocess
import sys
from dataclasses import dataclass

EXPECTED_TARGETS: dict[str, tuple[str, str | None]] = {
    "x86_64-unknown-linux-gnu": ("Advanced Micro Devices X86-64", "/lib64/ld-linux-x86-64.so.2"),
    "aarch64-unknown-linux-gnu": ("AArch64", "/lib/ld-linux-aarch64.so.1"),
    "x86_64-unknown-linux-musl": ("Advanced Micro Devices X86-64", None),
    "aarch64-unknown-linux-musl": ("AArch64", None),
}

# Only ubiquitous base-system glibc/libgcc shared libraries may appear in DT_NEEDED.
# Any extra dependency (e.g. libssl, libz, libstdc++, toolchain-private libs) fails
# the gate so manylinux build images cannot mask missing runtime libraries.
ALLOWED_GNU_DT_NEEDED: dict[str, frozenset[str]] = {
    "x86_64-unknown-linux-gnu": frozenset({
        "libc.so.6",
        "libm.so.6",
        "libdl.so.2",
        "libpthread.so.0",
        "librt.so.1",
        "libgcc_s.so.1",
        "ld-linux-x86-64.so.2",
    }),
    "aarch64-unknown-linux-gnu": frozenset({
        "libc.so.6",
        "libm.so.6",
        "libdl.so.2",
        "libpthread.so.0",
        "librt.so.1",
        "libgcc_s.so.1",
        "ld-linux-aarch64.so.1",
    }),
}

_VERSION_RE = re.compile(r"^([0-9]+)\.([0-9]+)(?:\.([0-9]+))?$")
_GLIBC_NAME_RE = re.compile(r"\bName:\s*(GLIBC_[^\s]+)")
_CPP_SYM_RE = re.compile(r"\bName:\s*((?:GLIBCXX|CXXABI)_[^\s]+)")
_NEEDED_RE = re.compile(r"\(NEEDED\)\s+Shared library:\s*\[([^\]]+)\]")
_RPATH_RE = re.compile(r"\((RPATH|RUNPATH)\)\s+Library (?:rpath|runpath):\s*\[([^\]]+)\]")
_INTERP_RE = re.compile(r"\[Requesting program interpreter:\s*([^\]]+)\]")
_CLASS_RE = re.compile(r"^\s*Class:\s*(.+?)\s*$", re.M)
_TYPE_RE = re.compile(r"^\s*Type:\s*([A-Z0-9_]+)\b", re.M)
_MACHINE_RE = re.compile(r"^\s*Machine:\s*(.+?)\s*$", re.M)
_ENTRY_RE = re.compile(r"^\s*Entry point address:\s*(0x[0-9a-fA-F]+)\s*$", re.M)
_LOAD_SEG_RE = re.compile(r"^\s*LOAD\s+", re.M)


@dataclass(frozen=True)
class ElfReport:
    elf_class: str
    elf_type: str
    machine: str
    entry_point: int
    has_load_segment: bool
    interpreter: str | None
    needed: tuple[str, ...]
    rpaths: tuple[str, ...]
    has_version_needs: bool
    glibc_reqs: tuple[str, ...]
    cpp_reqs: tuple[str, ...]
    max_glibc: tuple[int, int, int] | None


def parse_version_tuple(raw: str) -> tuple[int, int, int]:
    m = _VERSION_RE.match(raw.strip())
    if not m:
        raise ValueError(f"invalid version string {raw!r}: expected MAJOR.MINOR[.PATCH]")
    return (int(m.group(1)), int(m.group(2)), int(m.group(3) or "0"))


def format_version_tuple(ver: tuple[int, int, int]) -> str:
    return f"{ver[0]}.{ver[1]}" if ver[2] == 0 else f"{ver[0]}.{ver[1]}.{ver[2]}"


def parse_readelf(output: str) -> ElfReport:
    class_m = _CLASS_RE.search(output)
    type_m = _TYPE_RE.search(output)
    machine_m = _MACHINE_RE.search(output)
    entry_m = _ENTRY_RE.search(output)
    if not class_m or not type_m or not machine_m or not entry_m:
        raise ValueError("readelf output missing ELF Class, Type, Machine, or Entry point header")

    interp_m = _INTERP_RE.search(output)
    interpreter = interp_m.group(1).strip() if interp_m else None
    needed = tuple(_NEEDED_RE.findall(output))
    rpaths = tuple(m.group(2).strip() for m in _RPATH_RE.finditer(output))

    # Extract only the `Version needs section` block when present so symbol names
    # elsewhere cannot masquerade as version requirements.
    verneeds_idx = output.find("Version needs section")
    has_version_needs = verneeds_idx != -1
    verneeds_text = output[verneeds_idx:] if has_version_needs else ""
    glibc_reqs = tuple(dict.fromkeys(_GLIBC_NAME_RE.findall(verneeds_text)))
    cpp_reqs = tuple(dict.fromkeys(_CPP_SYM_RE.findall(verneeds_text)))

    max_glibc: tuple[int, int, int] | None = None
    for req in glibc_reqs:
        suffix = req.removeprefix("GLIBC_")
        if _VERSION_RE.match(suffix):
            ver = parse_version_tuple(suffix)
            if max_glibc is None or ver > max_glibc:
                max_glibc = ver

    return ElfReport(
        elf_class=class_m.group(1).strip(),
        elf_type=type_m.group(1).strip(),
        machine=machine_m.group(1).strip(),
        entry_point=int(entry_m.group(1), 16),
        has_load_segment=bool(_LOAD_SEG_RE.search(output)),
        interpreter=interpreter,
        needed=needed,
        rpaths=rpaths,
        has_version_needs=has_version_needs,
        glibc_reqs=glibc_reqs,
        cpp_reqs=cpp_reqs,
        max_glibc=max_glibc,
    )


def verify_elf(
    report: ElfReport,
    *,
    target: str,
    max_glibc: str | None = None,
    static_musl: bool = False,
) -> None:
    if target not in EXPECTED_TARGETS:
        raise ValueError(f"unsupported Linux target {target!r}")
    expected_machine, expected_interp = EXPECTED_TARGETS[target]

    if report.elf_class != "ELF64":
        raise ValueError(f"expected ELF64 binary, got {report.elf_class!r}")
    if report.elf_type not in {"EXEC", "DYN"}:
        raise ValueError(f"expected executable ELF Type (EXEC or DYN/PIE), got {report.elf_type!r}")
    if report.entry_point == 0:
        raise ValueError("ELF binary has zero entry point address (not a runnable executable)")
    if not report.has_load_segment:
        raise ValueError("ELF binary has no LOAD program headers")
    if report.machine != expected_machine:
        raise ValueError(
            f"ELF machine mismatch for {target}: expected {expected_machine!r}, got {report.machine!r}"
        )
    if report.rpaths:
        raise ValueError(f"unexpected RPATH/RUNPATH entries in release binary: {list(report.rpaths)}")
    if report.cpp_reqs:
        raise ValueError(f"unexpected C++ runtime symbol requirements: {list(report.cpp_reqs)}")

    if static_musl:
        if not target.endswith("-musl"):
            raise ValueError(f"--static-musl requires a *-musl target, got {target!r}")
        if report.interpreter is not None:
            raise ValueError(f"static musl binary must not have PT_INTERP (found {report.interpreter!r})")
        if report.needed:
            raise ValueError(f"static musl binary must not have DT_NEEDED entries (found {list(report.needed)})")
        if report.glibc_reqs:
            raise ValueError(f"static musl binary must not depend on GLIBC_* symbols: {list(report.glibc_reqs)}")
        return

    if not target.endswith("-gnu"):
        raise ValueError(f"glibc verification requires a *-gnu target, got {target!r}")
    if max_glibc is None:
        raise ValueError("--max-glibc is required for GNU target verification")
    ceiling = parse_version_tuple(max_glibc)

    if report.interpreter != expected_interp:
        raise ValueError(
            f"ELF interpreter mismatch for {target}: expected {expected_interp!r}, got {report.interpreter!r}"
        )
    allowed_needed = ALLOWED_GNU_DT_NEEDED[target]
    unexpected_needed = [lib for lib in report.needed if lib not in allowed_needed]
    if unexpected_needed:
        raise ValueError(
            f"unexpected DT_NEEDED shared library dependency for {target}: {', '.join(unexpected_needed)}"
        )
    if not report.has_version_needs:
        raise ValueError("ELF binary is missing a 'Version needs section' (.gnu.version_r)")
    if not report.glibc_reqs:
        raise ValueError("ELF binary has no GLIBC_* version requirements in .gnu.version_r")

    bad_special: list[str] = []
    too_new: list[str] = []
    for req in report.glibc_reqs:
        suffix = req.removeprefix("GLIBC_")
        if not _VERSION_RE.match(suffix):
            bad_special.append(req)
            continue
        if parse_version_tuple(suffix) > ceiling:
            too_new.append(req)

    if bad_special:
        raise ValueError(
            f"disallowed special glibc symbol requirement(s): {', '.join(sorted(bad_special))}"
        )
    if too_new:
        raise ValueError(
            f"glibc ceiling exceeded (max {format_version_tuple(ceiling)}): "
            f"{', '.join(sorted(too_new))}"
        )


def run_readelf(elf_path: pathlib.Path) -> str:
    env = dict(os.environ, LC_ALL="C")
    res = subprocess.run(
        ["readelf", "-W", "-h", "-l", "-d", "-V", str(elf_path)],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    return res.stdout


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Verify ELF ABI floor and linkage of Linux velvet-brain binaries.")
    ap.add_argument("binary", nargs="?", type=pathlib.Path, help="Path to ELF binary")
    ap.add_argument("--target", required=True, choices=sorted(EXPECTED_TARGETS))
    ap.add_argument("--max-glibc", default=None, help="Maximum allowed GLIBC version (e.g. 2.28)")
    ap.add_argument(
        "--static-musl",
        action="store_true",
        help="Assert fully static executable ELF (EXEC/DYN, non-zero entry, no PT_INTERP/DT_NEEDED)",
    )
    ap.add_argument(
        "--readelf-output",
        type=pathlib.Path,
        default=None,
        help="Optional captured `readelf -W -h -l -d -V` text file (for offline testing)",
    )
    args = ap.parse_args(argv)

    if args.readelf_output is None and args.binary is None:
        ap.error("provide either a binary path or --readelf-output")
    if args.readelf_output is not None and args.binary is not None:
        ap.error("provide only one of binary path or --readelf-output")

    try:
        raw = (
            args.readelf_output.read_text(encoding="utf-8")
            if args.readelf_output is not None
            else run_readelf(args.binary)
        )
        report = parse_readelf(raw)
        verify_elf(
            report,
            target=args.target,
            max_glibc=args.max_glibc,
            static_musl=args.static_musl,
        )
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    if args.static_musl:
        print(f"  [ok] ELF static executable ABI verified ({args.target}, {report.elf_type}, 0 DT_NEEDED, no PT_INTERP)")
    else:
        highest = format_version_tuple(report.max_glibc) if report.max_glibc else "none"
        needed_str = ", ".join(report.needed) if report.needed else "none"
        print(
            f"  [ok] ELF GNU ABI verified ({args.target}, {report.elf_type}, max GLIBC_{highest} <= {args.max_glibc}, "
            f"DT_NEEDED: {needed_str})"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
