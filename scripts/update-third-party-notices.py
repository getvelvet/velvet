#!/usr/bin/env python3
"""Generate and verify package-managed dependency notices in docs/legal/THIRD_PARTY_NOTICES.md.

Modes:
  python3 scripts/update-third-party-notices.py          # Regenerate the dependency section from Cargo metadata + Gradle + CI pins
  python3 scripts/update-third-party-notices.py --check  # Fast offline check (zero network/Cargo needed): enforces Cargo.lock, Gradle, CI, MIT boundary, and license allowlist
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
NOTICES_PATH = ROOT / "docs/legal/THIRD_PARTY_NOTICES.md"
CARGO_LOCK_PATH = ROOT / "Cargo.lock"
ANDROID_GRADLE_PATH = ROOT / "client-tv/android/app/build.gradle.kts"
CI_YML_PATH = ROOT / ".github/workflows/ci.yml"

BEGIN_MARKER = "<!-- BEGIN GENERATED DEPENDENCY NOTICES (scripts/update-third-party-notices.py) -->"
END_MARKER = "<!-- END GENERATED DEPENDENCY NOTICES -->"

WORKSPACE_CRATES = {
    "velvet-proto",
    "velvet-ranker",
    "velvet-db",
    "velvet-artwork",
    "velvet-plugins",
    "velvet-brain",
    "velvet-mcp",
}

# Permissive licenses compatible with both AGPL-3.0-only (core) and MIT (velvet-proto).
APPROVED_LICENSES = {
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "Unicode-3.0",
    "CDLA-Permissive-2.0",
    "0BSD",
    "Unlicense",
    "BSL-1.0",
}

# Crates that specify `license-file` instead of an SPDX string, audited manually.
AUDITED_LICENSE_FILES: dict[tuple[str, str], str] = {}

# Android dependencies from releaseRuntimeClasspath and coreLibraryDesugaring
# (excluding test-only JUnit / Robolectric / MockWebServer). Versions keyed to build.gradle.kts
# variables (`{media3}`, `{okhttp}`, `{kotlin}`, `{desugar}`) are substituted dynamically and verified by --check.
ANDROID_RUNTIME_DEPS = [
    ("androidx.media3:media3-exoplayer", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-exoplayer-hls", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-datasource-okhttp", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-ui", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-common", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-container", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-database", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-datasource", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-decoder", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.media3:media3-extractor", "{media3}", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.annotation:annotation", "1.6.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.annotation:annotation-experimental", "1.3.1", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.arch.core:core-common", "2.1.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.arch.core:core-runtime", "2.1.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.collection:collection", "1.2.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.concurrent:concurrent-futures", "1.0.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.core:core", "1.8.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.core:core-ktx", "1.5.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.customview:customview", "1.0.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.customview:customview-poolingcontainer", "1.0.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.exifinterface:exifinterface", "1.3.6", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.lifecycle:lifecycle-common", "2.3.1", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.lifecycle:lifecycle-runtime", "2.3.1", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.recyclerview:recyclerview", "1.3.0", "Apache-2.0", "The Android Open Source Project"),
    ("androidx.versionedparcelable:versionedparcelable", "1.1.1", "Apache-2.0", "The Android Open Source Project"),
    ("com.android.tools:desugar_jdk_libs", "{desugar}", "GPL-2.0-with-classpath-exception", "[OpenJDK desugared libraries](https://github.com/google/desugar_jdk_libs/blob/master/LICENSE)"),
    ("com.android.tools:desugar_jdk_libs_configuration", "{desugar}", "BSD-3-Clause", "[Copyright (c) 2016, the R8 project authors](https://r8.googlesource.com/r8/+/refs/heads/main/LICENSE)"),
    ("com.google.guava:guava", "33.3.1-android", "Apache-2.0", "Google LLC"),
    ("com.google.guava:failureaccess", "1.0.2", "Apache-2.0", "Google LLC"),
    ("com.squareup.okhttp3:okhttp", "{okhttp}", "Apache-2.0", "Square, Inc."),
    ("com.squareup.okio:okio", "3.6.0", "Apache-2.0", "Square, Inc."),
    ("org.jetbrains.kotlin:kotlin-stdlib", "{kotlin}", "Apache-2.0", "JetBrains s.r.o."),
    ("org.jetbrains.kotlin:kotlin-stdlib-jdk7", "1.9.10", "Apache-2.0", "JetBrains s.r.o."),
    ("org.jetbrains.kotlin:kotlin-stdlib-jdk8", "1.9.10", "Apache-2.0", "JetBrains s.r.o."),
    ("org.jetbrains:annotations", "13.0", "Apache-2.0", "JetBrains s.r.o."),
]

# Shared by `rusqlite` and `libsqlite3-sys`, which come from one repository.
RUSQLITE_COPYRIGHT = "Copyright (c) 2014 The rusqlite developers"
# Verbatim, so that `--check` needs no Cargo registry. Generating compares it to the crates.
RUSQLITE_LICENSE = f"""{RUSQLITE_COPYRIGHT}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE."""
RUSQLITE_NOTICE = f"""#### `rusqlite` and `libsqlite3-sys` (`MIT`)

```text
{RUSQLITE_LICENSE}
```"""

REQUIRED_LICENSE_MARKERS = [
    ("Apache License, Version 2.0", "Apache License\n                           Version 2.0, January 2004"),
    ("LLVM Exception", "LLVM Exceptions to the Apache 2.0 License"),
    ("MIT License", "Permission is hereby granted, free of charge, to any person obtaining a copy"),
    ("BSD 3-Clause License", "Redistribution and use in source and binary forms, with or without"),
    ("ISC License", "Permission to use, copy, modify, and/or distribute this software for any"),
    ("Unicode-3.0", "UNICODE LICENSE V3"),
    ("CDLA-Permissive-2.0", "Community Data License Agreement - Permissive - Version 2.0"),
    ("ring BoringSSL notice", "See LICENSE-BoringSSL for code that was sourced from BoringSSL"),
]


def _normalize_spdx(expr: str) -> str:
    expr = expr.strip()
    # Normalize legacy Cargo slash separators (`MIT/Apache-2.0`, `Apache-2.0 / MIT`).
    expr = re.sub(r"\s*/\s*", " OR ", expr)
    return re.sub(r"\s+", " ", expr)


def is_license_expression_approved(expr: str) -> bool:
    """Return True iff every AND-clause has at least one OR-alternative in APPROVED_LICENSES."""
    norm = _normalize_spdx(expr)
    if not norm:
        return False

    # Strip outer parens recursively when evaluating AND / OR clauses.
    def eval_expr(s: str) -> bool:
        s = s.strip()
        while s.startswith("(") and s.endswith(")"):
            depth = 0
            balanced_outer = True
            for i, ch in enumerate(s):
                if ch == "(":
                    depth += 1
                elif ch == ")":
                    depth -= 1
                    if depth == 0 and i != len(s) - 1:
                        balanced_outer = False
                        break
            if balanced_outer and depth == 0:
                s = s[1:-1].strip()
            else:
                break

        # Split top-level AND first (lower precedence? In SPDX AND binds tighter than OR,
        # so split top-level OR first, then top-level AND).
        or_parts = _split_top_level(s, " OR ")
        if len(or_parts) > 1:
            return any(eval_expr(part) for part in or_parts)

        and_parts = _split_top_level(s, " AND ")
        if len(and_parts) > 1:
            return all(eval_expr(part) for part in and_parts)

        return s in APPROVED_LICENSES

    return eval_expr(norm)


def _split_top_level(s: str, sep: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    start = 0
    i = 0
    n = len(s)
    sep_len = len(sep)
    while i < n:
        ch = s[i]
        if ch == "(":
            depth += 1
            i += 1
        elif ch == ")":
            depth -= 1
            i += 1
        elif depth == 0 and s[i : i + sep_len] == sep:
            parts.append(s[start:i])
            i += sep_len
            start = i
        else:
            i += 1
    parts.append(s[start:])
    return parts


def parse_gradle_versions() -> dict[str, str]:
    app_gradle = ANDROID_GRADLE_PATH.read_text(encoding="utf-8")
    root_gradle = (ROOT / "client-tv/android/build.gradle.kts").read_text(encoding="utf-8")

    m_media3 = re.search(r'val\s+media3\s*=\s*"([^"]+)"', app_gradle)
    m_desugar = re.search(r'coreLibraryDesugaring\("com\.android\.tools:desugar_jdk_libs:([^"]+)"', app_gradle)
    assert m_desugar, "could not parse desugar_jdk_libs version from client-tv/android/app/build.gradle.kts"
    m_okhttp = re.search(r'com\.squareup\.okhttp3:okhttp:([^"]+)"', app_gradle)
    m_kotlin = re.search(r'id\("org\.jetbrains\.kotlin\.android"\)\s+version\s+"([^"]+)"', root_gradle)
    assert m_media3, "could not parse media3 version from client-tv/android/app/build.gradle.kts"
    assert m_okhttp, "could not parse okhttp version from client-tv/android/app/build.gradle.kts"
    assert m_kotlin, "could not parse Kotlin plugin version from client-tv/android/build.gradle.kts"

    # Zero-GMS guard: no implementation() dependency may reference GMS or Firebase.
    for line in app_gradle.splitlines():
        if "implementation(" in line and ("com.google.android.gms" in line or "com.google.firebase" in line):
            raise AssertionError(f"Zero-GMS violation in {ANDROID_GRADLE_PATH}: {line.strip()}")

    return {
        "media3": m_media3.group(1),
        "desugar": m_desugar.group(1),
        "okhttp": m_okhttp.group(1),
        "kotlin": m_kotlin.group(1),
    }


def parse_ci_plugin_versions() -> dict[str, str]:
    ci = CI_YML_PATH.read_text(encoding="utf-8")
    m_moon = re.search(r'^\s*MOONBIT_VERSION:\s*"([^"]+)"', ci, re.M)
    m_wit = re.search(r'^\s*WIT_BINDGEN_VERSION:\s*"([^"]+)"', ci, re.M)
    assert m_moon, "could not parse MOONBIT_VERSION from .github/workflows/ci.yml"
    assert m_wit, "could not parse WIT_BINDGEN_VERSION from .github/workflows/ci.yml"
    return {
        "moonbit": m_moon.group(1),
        "wit_bindgen": m_wit.group(1),
    }


def parse_cargo_lock() -> tuple[list[tuple[str, str]], dict[tuple[str, str], list[str]]]:
    lock = tomllib.loads(CARGO_LOCK_PATH.read_text(encoding="utf-8"))
    pkgs: list[tuple[str, str]] = []
    deps_map: dict[tuple[str, str], list[str]] = {}
    for p in lock["package"]:
        name = p["name"]
        ver = p["version"]
        deps_map[(name, ver)] = p.get("dependencies", [])
        if name not in WORKSPACE_CRATES:
            pkgs.append((name, ver))
    pkgs.sort(key=lambda x: (x[0].lower(), x[0], x[1]))
    return pkgs, deps_map


def check_mit_boundary(deps_map: dict[tuple[str, str], list[str]], crate_licenses: dict[tuple[str, str], str]) -> None:
    """Verify velvet-proto has zero AGPL/workspace deps and only permissive MIT-compatible deps."""
    proto_manifest = ROOT / "crates/velvet-proto/Cargo.toml"
    try:
        proto_package = tomllib.loads(proto_manifest.read_text(encoding="utf-8"))["package"]
    except (OSError, tomllib.TOMLDecodeError, KeyError) as exc:
        raise AssertionError(f"MIT boundary violation: cannot read [package] from {proto_manifest}: {exc}") from exc
    if proto_package.get("license") != "MIT":
        raise AssertionError(
            f"MIT boundary violation: {proto_manifest.relative_to(ROOT)} must declare package.license = \"MIT\" "
            f"(found {proto_package.get('license')!r}); the wire protocol crate stays MIT, not the workspace AGPL-3.0-only"
        )
    if "license-file" in proto_package:
        raise AssertionError(
            f"MIT boundary violation: {proto_manifest.relative_to(ROOT)} must not set package.license-file; "
            "declare the SPDX expression package.license = \"MIT\" instead"
        )

    proto_keys = [k for k in deps_map if k[0] == "velvet-proto"]
    assert proto_keys, "velvet-proto not found in Cargo.lock"

    by_name: dict[str, list[tuple[str, str]]] = {}
    for k in deps_map:
        by_name.setdefault(k[0], []).append(k)

    visited: set[tuple[str, str]] = set()
    stack = list(proto_keys)
    while stack:
        cur = stack.pop()
        if cur in visited:
            continue
        visited.add(cur)
        for dep in deps_map.get(cur, []):
            parts = dep.split()
            d_name = parts[0]
            if d_name in WORKSPACE_CRATES and d_name != "velvet-proto":
                raise AssertionError(f"MIT boundary violation: velvet-proto transitively depends on workspace crate {d_name}")
            if len(parts) >= 2:
                target = (d_name, parts[1])
                if target in deps_map:
                    stack.append(target)
            else:
                for cand in by_name.get(d_name, []):
                    stack.append(cand)

    for k in visited:
        if k[0] == "velvet-proto":
            continue
        lic = crate_licenses.get(k)
        if not lic or not is_license_expression_approved(lic):
            raise AssertionError(f"MIT boundary violation: velvet-proto dep {k[0]} {k[1]} has unapproved license {lic!r}")


def _read_crate_file(pkg_dirs: dict[str, pathlib.Path], crate: str, filename: str) -> str:
    p = pkg_dirs[crate] / filename
    if not p.is_file():
        raise AssertionError(f"Expected license/notice file {p} not found")
    return p.read_text(encoding="utf-8", errors="replace").strip()


def generate_section() -> str:
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"]
    res = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(
            "cargo metadata --offline failed (run `cargo fetch --locked` first so all platform crates are cached):\n"
            + res.stderr
        )
    meta = json.loads(res.stdout)
    ws_ids = set(meta["workspace_members"])

    rows: list[tuple[str, str, str, str]] = []
    crate_licenses: dict[tuple[str, str], str] = {}
    pkg_dirs: dict[str, pathlib.Path] = {}
    special_notices: list[tuple[str, str, str]] = []

    for p in meta["packages"]:
        if p["id"] in ws_ids:
            continue
        name = p["name"]
        ver = p["version"]
        pkg_dir = pathlib.Path(p["manifest_path"]).parent
        pkg_dirs[name] = pkg_dir

        lic = p.get("license")
        if not lic:
            lf = p.get("license_file")
            if (name, lf) in AUDITED_LICENSE_FILES:
                lic = AUDITED_LICENSE_FILES[(name, lf)]
            else:
                raise AssertionError(f"Crate {name} {ver} has no SPDX license and is not in AUDITED_LICENSE_FILES (license_file={lf!r})")
        if not is_license_expression_approved(lic):
            raise AssertionError(f"Crate {name} {ver} has unapproved license expression: {lic!r}")

        repo = p.get("repository") or p.get("homepage") or f"https://crates.io/crates/{name}"
        rows.append((name, ver, lic, repo))
        crate_licenses[(name, ver)] = lic

        # Collect NOTICE files shipped inside crates (Apache-2.0 §4(d) / attribution notices).
        for f in sorted(pkg_dir.iterdir()):
            if f.is_file() and f.name.upper().startswith("NOTICE"):
                txt = f.read_text(encoding="utf-8", errors="replace").strip()
                if txt:
                    special_notices.append((f"{name} {ver} (`{f.name}`)", name, txt))

    rows.sort(key=lambda r: (r[0].lower(), r[0], r[1]))

    lock_pkgs, deps_map = parse_cargo_lock()
    if [(r[0], r[1]) for r in rows] != lock_pkgs:
        raise AssertionError("cargo metadata external packages do not match Cargo.lock 1:1")
    check_mit_boundary(deps_map, crate_licenses)

    gradle_vers = parse_gradle_versions()
    ci_vers = parse_ci_plugin_versions()

    lines: list[str] = [
        BEGIN_MARKER,
        "",
        "## Package-Managed Dependencies",
        "",
        "The tables and license texts below are generated from [`Cargo.lock`](../../Cargo.lock), [`client-tv/android/app/build.gradle.kts`](../../client-tv/android/app/build.gradle.kts), and [`.github/workflows/ci.yml`](../../.github/workflows/ci.yml) by [`scripts/update-third-party-notices.py`](../../scripts/update-third-party-notices.py) and checked mechanically by `scripts/check-contracts.py`.",
        "",
        "### Android TV / Fire TV Runtime Dependencies",
        "",
        "Runtime libraries and core library desugaring configuration for `velvet-tv.apk`. The APK has no Google Play Services or Firebase dependencies.",
        "",
        "| Artifact | Version | License | Copyright / Project |",
        "| :--- | :--- | :--- | :--- |",
    ]
    for coord, ver_tmpl, lic, holder in ANDROID_RUNTIME_DEPS:
        ver = ver_tmpl.format(**gradle_vers)
        lines.append(f"| `{coord}` | `{ver}` | `{lic}` | {holder} |")

    lines.extend(
        [
            "",
            "### MoonBit Wasm Plugin Runtime",
            "",
            "Compiled into the core WebAssembly provider components (`tmdb`, `trakt`, `anilist`).",
            "",
            "| Component | Version | License | Upstream |",
            "| :--- | :--- | :--- | :--- |",
            f"| MoonBit `core` standard library | `{ci_vers['moonbit']}` | `Apache-2.0` | `https://github.com/moonbitlang/core` |",
            f"| `wit-bindgen` guest runtime | `{ci_vers['wit_bindgen']}` | `Apache-2.0 WITH LLVM-exception` | `https://github.com/bytecodealliance/wit-bindgen` |",
            "",
            f"### Rust Workspace Dependencies ({len(rows)} crates)",
            "",
            "Compiled into `velvet-brain` release binaries and container images (across Linux, macOS, and Windows targets). Every crate carries an AGPL-3.0-compatible permissive license; `velvet-proto`'s transitive dependencies are strictly permissive and MIT-compatible.",
            "",
            "| Crate | Version | License | Source |",
            "| :--- | :--- | :--- | :--- |",
        ]
    )
    for name, ver, lic, repo in rows:
        lines.append(f"| `{name}` | `{ver}` | `{lic}` | {repo} |")

    for crate in ("rusqlite", "libsqlite3-sys"):
        if _read_crate_file(pkg_dirs, crate, "LICENSE") != RUSQLITE_LICENSE:
            raise AssertionError(f"The LICENSE of {crate} is no longer RUSQLITE_LICENSE; update its notice")

    # Crate-specific NOTICE and custom license attributions.
    lines.extend(
        [
            "",
            "### Crate-Specific Notices & Attributions",
            "",
            "#### `ring` (`Apache-2.0 AND ISC` + BoringSSL / OpenSSL / SSLeay)",
            "",
            "```text",
            _read_crate_file(pkg_dirs, "ring", "LICENSE"),
            "",
            "--- LICENSE-other-bits ---",
            _read_crate_file(pkg_dirs, "ring", "LICENSE-other-bits"),
            "",
            "--- LICENSE-BoringSSL ---",
            _read_crate_file(pkg_dirs, "ring", "LICENSE-BoringSSL"),
            "```",
            "",
            "#### SQLite 3 Amalgamation (Public Domain, bundled via `libsqlite3-sys`)",
            "",
            "```text",
            "The author disclaims copyright to the SQLite source code. In place of a legal notice,",
            "SQLite is dedicated to the public domain (https://www.sqlite.org/copyright.html).",
            "```",
            "",
            RUSQLITE_NOTICE,
        ]
    )
    for heading, _crate, txt in special_notices:
        lines.extend(["", f"#### {heading}", "", "```text", txt, "```"])

    # Deduplicated verbatim full texts of dependency licenses, read directly from Cargo registry.
    license_texts = [
        ("Apache License, Version 2.0 (with LLVM Exception)", _read_crate_file(pkg_dirs, "wasmtime", "LICENSE")),
        ("MIT License", _read_crate_file(pkg_dirs, "serde", "LICENSE-MIT")),
        ("BSD 3-Clause License", _read_crate_file(pkg_dirs, "subtle", "LICENSE")),
        ("ISC License", _read_crate_file(pkg_dirs, "untrusted", "LICENSE.txt")),
        ("zlib License", _read_crate_file(pkg_dirs, "zune-core", "LICENSE-ZLIB")),
        ("Unicode License v3 (`Unicode-3.0`)", _read_crate_file(pkg_dirs, "icu_normalizer", "LICENSE")),
        (
            "Community Data License Agreement — Permissive, Version 2.0 (`CDLA-Permissive-2.0`)",
            _read_crate_file(pkg_dirs, "webpki-roots", "LICENSE"),
        ),
    ]

    lines.extend(["", "### Dependency License Texts"])
    for title, text in license_texts:
        lines.extend(["", f"#### {title}", "", "```text", text, "```"])

    lines.extend(["", END_MARKER])
    return "\n".join(lines)


def check_notices() -> None:
    text = NOTICES_PATH.read_text(encoding="utf-8")
    if BEGIN_MARKER not in text or END_MARKER not in text:
        raise AssertionError(
            f"{NOTICES_PATH} is missing generated dependency markers; run `python3 scripts/update-third-party-notices.py`"
        )
    block = text.split(BEGIN_MARKER, 1)[1].split(END_MARKER, 1)[0]

    # 1. Parse recorded Rust crate table and compare 1:1 against Cargo.lock.
    rust_section = block.split("### Rust Workspace Dependencies", 1)[1].split("### Crate-Specific Notices", 1)[0]
    recorded_rows: list[tuple[str, str]] = []
    crate_licenses: dict[tuple[str, str], str] = {}
    for line in rust_section.splitlines():
        m = re.match(r"^\|\s*`([^`]+)`\s*\|\s*`([^`]+)`\s*\|\s*`([^`]+)`\s*\|", line)
        if not m:
            continue
        name, ver, lic = m.group(1), m.group(2), m.group(3)
        if not is_license_expression_approved(lic):
            raise AssertionError(f"Unapproved license in THIRD_PARTY_NOTICES.md for {name} {ver}: {lic!r}")
        recorded_rows.append((name, ver))
        crate_licenses[(name, ver)] = lic

    lock_pkgs, deps_map = parse_cargo_lock()
    recorded_set = set(recorded_rows)
    lock_set = set(lock_pkgs)
    missing = sorted(lock_set - recorded_set)
    extra = sorted(recorded_set - lock_set)
    if missing or extra or len(recorded_rows) != len(lock_pkgs):
        raise AssertionError(
            "docs/legal/THIRD_PARTY_NOTICES.md Rust crate table is out of sync with Cargo.lock "
            f"(missing={missing[:5]}, extra={extra[:5]}). Run: python3 scripts/update-third-party-notices.py"
        )

    # 2. Enforce velvet-proto MIT boundary.
    check_mit_boundary(deps_map, crate_licenses)

    # 3. Verify Android direct versions and MoonBit/wit-bindgen pins match build.gradle.kts & ci.yml.
    gradle_vers = parse_gradle_versions()
    for coord, ver_tmpl, lic, holder in ANDROID_RUNTIME_DEPS:
        ver = ver_tmpl.format(**gradle_vers)
        needle = f"| `{coord}` | `{ver}` | `{lic}` | {holder} |"
        if needle not in block:
            raise AssertionError(
                f"docs/legal/THIRD_PARTY_NOTICES.md missing Android dependency entry {needle!r}. "
                "Run: python3 scripts/update-third-party-notices.py"
            )

    ci_vers = parse_ci_plugin_versions()
    if f"| MoonBit `core` standard library | `{ci_vers['moonbit']}` |" not in block:
        raise AssertionError(
            "docs/legal/THIRD_PARTY_NOTICES.md MoonBit version does not match .github/workflows/ci.yml. "
            "Run: python3 scripts/update-third-party-notices.py"
        )
    if f"| `wit-bindgen` guest runtime | `{ci_vers['wit_bindgen']}` |" not in block:
        raise AssertionError(
            "docs/legal/THIRD_PARTY_NOTICES.md wit-bindgen version does not match .github/workflows/ci.yml. "
            "Run: python3 scripts/update-third-party-notices.py"
        )

    # 4. Verify required verbatim license texts are present.
    for label, marker in REQUIRED_LICENSE_MARKERS:
        if marker not in block:
            raise AssertionError(f"docs/legal/THIRD_PARTY_NOTICES.md missing full text for {label}")

    # The copyright line is counted on its own: a second, truncated notice also has it.
    for label, needle in (("complete notice", RUSQLITE_NOTICE), ("copyright line", RUSQLITE_COPYRIGHT)):
        if (count := text.count(needle)) != 1 or needle not in block:
            raise AssertionError(
                f"docs/legal/THIRD_PARTY_NOTICES.md must have the {label} of rusqlite / libsqlite3-sys "
                f"exactly once in the generated section, found {count}. "
                "Run: python3 scripts/update-third-party-notices.py"
            )

    print(
        f"  [ok] Third-party notices parity: {len(lock_pkgs)} Rust crates, "
        f"{len(ANDROID_RUNTIME_DEPS)} Android runtime artifacts, MoonBit/wit-bindgen pins, "
        "MIT boundary, and full license texts verified"
    )


def update_notices() -> None:
    generated = generate_section()
    current = NOTICES_PATH.read_text(encoding="utf-8")
    if BEGIN_MARKER in current and END_MARKER in current:
        prefix = current.split(BEGIN_MARKER, 1)[0].rstrip()
        suffix = current.split(END_MARKER, 1)[1]
        updated = f"{prefix}\n\n{generated}{suffix}"
    else:
        updated = f"{current.rstrip()}\n\n---\n\n{generated}\n"
    NOTICES_PATH.write_text(updated, encoding="utf-8")
    print(f"Updated {NOTICES_PATH.relative_to(ROOT)} ({len(updated.encode('utf-8'))} bytes)")
    check_notices()


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate or verify package-managed third-party notices.")
    parser.add_argument("--check", action="store_true", help="Verify THIRD_PARTY_NOTICES.md matches Cargo.lock, Gradle, and CI pins without modifying files.")
    args = parser.parse_args()
    if args.check:
        check_notices()
    else:
        update_notices()
    return 0


if __name__ == "__main__":
    sys.exit(main())
