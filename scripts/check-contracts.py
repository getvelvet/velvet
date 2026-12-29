#!/usr/bin/env python3
"""Fast cross-layer contract, ABI, asset-budget, and toolchain-pin verifier.

Checks:
  1. Kotlin <-> Zig JNI export parity (VelvetNativeBridge.kt vs platform/jni.zig)
     plus optional `nm -D` ELF symbol verification on built libvelvet_engine.so files.
  2. Kotlin <-> Zig enum code & wire parity (DpadAction, NavSound, CaptionStyle/SubtitleStyle,
     CaptionColor/SubtitleColor including wire labels and the legacy "off" style alias).
  3. Toolchain version & SHA-256 pin agreement across Dockerfile, release.yml, ci.yml,
     client-tv/engine/build.zig, and client-tv/android/app/build.gradle.kts.
  4. Web Remote subsetted font byte budgets.
  5. Pure-Rust ranker contract (no stale generated Goose C artifacts or references to them), and
     every repository file the Dockerfile and release.yml package exists.
  6. Discovery catalog parity: velvet-brain series.rs `build_discovery_catalog` vs the TV
     engine's `BUILTIN_CATEGORIES` defaults (ids, labels, groups, sections, order), including
     the Movies Studios / Series Networks shelves.
  7. Unraid and TrueNAS SCALE templates vs Docker Compose and the runtime image.
  8. HTTP API reference parity: every (method, path) mounted by velvet-brain's `create_router`
     and the routers it merges vs docs/openapi.yaml and docs/API.md, plus OpenAPI `$ref` targets.
  9. Self-hosted runner isolation: only release.yml may use one, and only in a protected environment.
 10. Windowless subprocesses: production Rust spawns through velvet-brain's `process.rs` helpers, so
     velvet-brainw.exe never flashes a console window on Windows.
"""

from __future__ import annotations

import argparse
import functools
import hashlib
import json
import pathlib
import plistlib
import re
import shlex
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

from ndk_tools import binutil, ndk_sysroot

ROOT = pathlib.Path(__file__).resolve().parent.parent

KOTLIN_TO_JNI_PARAM = {
    "Int": "jni.jint",
    "Float": "jni.jfloat",
    "Boolean": "jni.jboolean",
    "String": "jni.jstring",
    "ByteArray": "jni.jbyteArray",
    "ByteBuffer": "jni.jobject",
}

KOTLIN_TO_JNI_RET = {
    "Unit": "void",
    "Int": "jni.jint",
    "Boolean": "jni.jboolean",
    "String": "jni.jstring",
    "String?": "jni.jstring",
}


def strip_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    text = re.sub(r"//[^\n]*", "", text)
    return text


def parse_kotlin_natives(path: pathlib.Path) -> dict[str, tuple[list[str], str]]:
    text = strip_comments(path.read_text(encoding="utf-8"))
    out: dict[str, tuple[list[str], str]] = {}
    pat = re.compile(
        r"external\s+fun\s+(\w+)\s*\(([^)]*)\)(?:\s*:\s*([A-Za-z0-9_?]+))?",
        re.S,
    )
    for m in pat.finditer(text):
        name = m.group(1)
        raw_params = m.group(2).strip()
        ret = (m.group(3) or "Unit").strip()
        params: list[str] = []
        if raw_params:
            for item in raw_params.split(","):
                item = item.strip()
                if not item:
                    continue
                _, ty = item.split(":", 1)
                ty = ty.strip()
                if ty not in KOTLIN_TO_JNI_PARAM:
                    raise AssertionError(f"Unsupported Kotlin JNI param type {ty!r} in {name}")
                params.append(KOTLIN_TO_JNI_PARAM[ty])
        if ret not in KOTLIN_TO_JNI_RET:
            raise AssertionError(f"Unsupported Kotlin JNI return type {ret!r} in {name}")
        out[name] = (params, KOTLIN_TO_JNI_RET[ret])
    return out


def parse_zig_jni_exports(path: pathlib.Path) -> dict[str, tuple[list[str], str]]:
    text = strip_comments(path.read_text(encoding="utf-8"))
    out: dict[str, tuple[list[str], str]] = {}
    pat = re.compile(
        r"pub\s+export\s+fn\s+Java_tv_getvelvet_VelvetNativeBridge_(\w+)\s*\(([^)]*)\)\s*callconv\([^\)]+\)\s*([A-Za-z0-9_.]+)",
        re.S,
    )
    for m in pat.finditer(text):
        name = m.group(1)
        raw_params = [p.strip() for p in m.group(2).split(",") if p.strip()]
        ret = m.group(3).strip()
        if len(raw_params) < 2:
            raise AssertionError(f"Zig JNI export {name} has fewer than 2 prefix args (env, jobject/jclass)")
        # Drop leading (env, jobject/jclass)
        params = [p.split(":", 1)[1].strip() for p in raw_params[2:]]
        out[name] = (params, ret)
    return out


ARM64_LOAD_ALIGN = 0x4000  # Android 15+ 16 KiB page size; matches build.zig `link_z_max_page_size`.


@functools.lru_cache(maxsize=1)
def android_api_level() -> str:
    gradle = (ROOT / "client-tv/android/app/build.gradle.kts").read_text(encoding="utf-8")
    zig = (ROOT / "client-tv/engine/build.zig").read_text(encoding="utf-8")
    sdk = extract_unique(strip_comments(gradle), r"\bminSdk\s*=\s*(\d+)\b", "Gradle minSdk")
    native = extract_unique(strip_comments(zig), r"const\s+android_api_level\s*:\s*u32\s*=\s*(\d+);", "Zig Android API")
    if sdk != native:
        raise AssertionError(f"Android API drift: Gradle minSdk {sdk} != build.zig android_api_level {native}")
    return sdk


def check_android_imports(so: pathlib.Path, machine: str, undef: str) -> None:
    root = ndk_sysroot()
    if root is None:
        print(f"  [skip] {so}: no Android NDK sysroot for import checks")
        return
    triple = {"ARM": "arm-linux-androideabi", "AArch64": "aarch64-linux-android"}.get(machine)
    if not triple:
        raise AssertionError(f"{so}: unsupported Android ELF machine {machine}")
    api = android_api_level()
    directory = root / "usr/lib" / triple / api
    # nm -D -u marks strong imports U and optional weak references w/v.
    imports = {fields[1] for line in undef.splitlines() if (fields := line.split()) and fields[0] == "U"}
    exports = set()
    for library in ("libc.so", "liblog.so", "libGLESv3.so"):
        stub = directory / library
        if not stub.is_file():
            raise AssertionError(f"Missing Android API {api} NDK stub: {stub}")
        symbols = subprocess.run(
            [binutil("nm"), "-D", "--defined-only", str(stub)], capture_output=True, text=True, check=True
        ).stdout
        for line in symbols.splitlines():
            if line.strip():
                # A default definition foo@@LIBC satisfies both foo and foo@LIBC.
                name = line.split()[-1]
                exports.add(name.replace("@@", "@"))
                exports.add(name.partition("@@")[0])
    if missing := imports - exports:
        raise AssertionError(f"{so}: strong imports missing from Android API {api} {triple} stubs: {sorted(missing)}")
    print(f"  [ok] {triple}: {len(imports)} strong imports resolved against Android API {api} NDK stubs")


def check_android_so_elf(so: pathlib.Path) -> None:
    """Kiln's full Android pre-29 TLS gate plus the arm64 16 KiB LOAD alignment gate.

    Pre-29 bionic refuses to `dlopen` a `-shared` library that uses native ELF TLS (added in API 29),
    so any `PT_TLS` segment, `.tdata`/`.tbss` section, TLS-typed relocation (TPOFF/DTPMOD/DTPOFF/
    TLSDESC/...) or `__tls_get_addr` import is fatal. Emulated TLS (`__emutls_*`, used by Clay's C
    `-femulated-tls` globals) rides ordinary ABS/GLOB_DAT/JUMP_SLOT relocations and stays allowed.
    """

    reader = binutil("readelf")

    def readelf(*flags: str) -> str:
        return subprocess.run([reader, *flags, str(so)], capture_output=True, text=True, check=True).stdout

    header = readelf("-hW")
    machine = re.search(r"^\s*Machine:\s*(.+?)\s*$", header, re.M)
    if not machine:
        raise AssertionError(f"Could not read the ELF machine of {so}")
    is_arm64 = "AArch64" in machine.group(1)
    problems: list[str] = []

    segments = readelf("-lW")
    tls_segments = [line.strip() for line in segments.splitlines() if line.split()[:1] == ["TLS"]]
    if tls_segments:
        problems.append(f"PT_TLS segment(s): {tls_segments}")
    if is_arm64:
        bad_align = [
            line.strip()
            for line in segments.splitlines()
            if line.split()[:1] == ["LOAD"] and int(line.split()[-1], 16) != ARM64_LOAD_ALIGN
        ]
        if bad_align:
            problems.append(f"arm64 LOAD segment(s) not aligned to {ARM64_LOAD_ALIGN:#x} (16 KiB pages): {bad_align}")
        if not any(line.split()[:1] == ["LOAD"] for line in segments.splitlines()):
            problems.append("no LOAD segments found")

    sections = readelf("-SW")
    tls_sections = sorted(set(re.findall(r"\s(\.t(?:data|bss)(?:\.[\w.]*)?)\s", sections)))
    if tls_sections:
        problems.append(f"TLS section(s): {tls_sections}")

    tls_relocs = []
    for line in readelf("-rW").splitlines():
        fields = line.split()
        if len(fields) >= 3 and fields[2].startswith("R_") and "TLS" in fields[2]:
            tls_relocs.append(line.strip())
    if tls_relocs:
        kinds = sorted({line.split()[2] for line in tls_relocs})
        problems.append(f"{len(tls_relocs)} TLS relocation(s) {kinds}")

    undef = subprocess.run([binutil("nm"), "-D", "-u", str(so)], capture_output=True, text=True, check=True).stdout
    check_android_imports(so, machine.group(1), undef)
    tls_imports = [line.split()[-1] for line in undef.splitlines() if line.strip() and "__tls_get_addr" in line]
    if tls_imports:
        problems.append(f"API 29+ ELF TLS import(s) {tls_imports}")

    if problems:
        raise AssertionError(f"{so} fails the Android ELF gate (pre-29 bionic has no native ELF TLS; arm64 needs 16 KiB LOAD alignment): " + "; ".join(problems))


def check_jni_parity(so_paths: list[pathlib.Path]) -> None:
    api = android_api_level()
    kt_path = ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/VelvetNativeBridge.kt"
    zig_path = ROOT / "client-tv/engine/src/platform/jni.zig"
    kt = parse_kotlin_natives(kt_path)
    zig = parse_zig_jni_exports(zig_path)
    assert kt, "No external fun declarations found in VelvetNativeBridge.kt"
    if set(kt.keys()) != set(zig.keys()):
        only_kt = sorted(set(kt) - set(zig))
        only_zig = sorted(set(zig) - set(kt))
        raise AssertionError(f"JNI export set mismatch: only Kotlin={only_kt}, only Zig={only_zig}")
    for name in sorted(kt):
        if kt[name] != zig[name]:
            raise AssertionError(f"JNI signature mismatch for {name}: Kotlin={kt[name]} vs Zig={zig[name]}")

    for so in so_paths:
        if not so.exists():
            raise AssertionError(f"Expected built shared library missing: {so}")
        res = subprocess.run([binutil("nm"), "-D", "--defined-only", str(so)], capture_output=True, text=True, check=True)
        exported = {
            line.split()[-1]
            for line in res.stdout.splitlines()
            if len(line.split()) >= 3
        }
        missing = [
            f"Java_tv_getvelvet_VelvetNativeBridge_{name}"
            for name in sorted(kt)
            if f"Java_tv_getvelvet_VelvetNativeBridge_{name}" not in exported
        ]
        if missing:
            raise AssertionError(f"{so} is missing exported JNI symbols: {missing}")
        check_android_so_elf(so)
    print(f"  [ok] Android API {api}, JNI parity: {len(kt)} exports match VelvetNativeBridge.kt <-> jni.zig" + (f" + {len(so_paths)} .so ELF(s) (pre-29 TLS-free, arm64 16 KiB LOAD-aligned)" if so_paths else ""))


def check_enum_parity() -> None:
    proto_kt = (ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/VelvetProtocol.kt").read_text(encoding="utf-8")
    nav_kt = (ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/NavSoundConfig.kt").read_text(encoding="utf-8")
    types_zig = (ROOT / "client-tv/engine/src/core/types.zig").read_text(encoding="utf-8")

    # DpadAction
    dpad_block_kt = re.search(r"enum\s+class\s+DpadAction[^{]*\{([^}]*)\}", proto_kt, re.S)
    assert dpad_block_kt, "DpadAction not found in VelvetProtocol.kt"
    kt_dpad = {
        m.group(2): int(m.group(1))
        for m in re.finditer(r"[A-Z0-9_]+\(\s*(\d+)\s*,\s*\"([^\"]+)\"\s*\)", dpad_block_kt.group(1))
    }
    dpad_block_zig = re.search(r"pub\s+const\s+DpadAction\s*=\s*enum\(i32\)\s*\{(.*?)pub\s+fn", types_zig, re.S)
    assert dpad_block_zig, "DpadAction not found in types.zig"
    zig_dpad = {
        m.group(1): int(m.group(2))
        for m in re.finditer(r"([a-z0-9_]+)\s*=\s*(\d+)\s*,", dpad_block_zig.group(1))
    }
    if kt_dpad != zig_dpad:
        raise AssertionError(f"DpadAction mismatch: Kotlin={kt_dpad} vs Zig={zig_dpad}")

    # NavSound
    nav_block_kt = re.search(r"enum\s+class\s+NavSound[^{]*\{(.*?)companion\s+object", nav_kt, re.S)
    assert nav_block_kt, "NavSound not found in NavSoundConfig.kt"
    kt_nav = {
        m.group(2): int(m.group(1))
        for m in re.finditer(r"[A-Z0-9_]+\(\s*(\d+)\s*,\s*\"([^\"]+)\"", nav_block_kt.group(1))
    }
    nav_block_zig = re.search(r"pub\s+const\s+NavSound\s*=\s*enum\(i32\)\s*\{(.*?)pub\s+fn", types_zig, re.S)
    assert nav_block_zig, "NavSound not found in types.zig"
    zig_nav = {
        m.group(1): int(m.group(2))
        for m in re.finditer(r"([a-z0-9_]+)\s*=\s*(\d+)\s*,", nav_block_zig.group(1))
    }
    if kt_nav != zig_nav:
        raise AssertionError(f"NavSound mismatch: Kotlin={kt_nav} vs Zig={zig_nav}")
    print(f"  [ok] Enum parity: DpadAction ({len(kt_dpad)}), NavSound ({len(kt_nav)}) match Kotlin <-> Zig")


def _zig_enum_block(types_zig: str, name: str) -> str:
    m = re.search(rf"pub\s+const\s+{name}\s*=\s*enum\s*\{{(.*?)\n\}};", types_zig, re.S)
    assert m, f"{name} not found in types.zig"
    return m.group(1)


def _zig_switch_strings(block: str, fn: str) -> dict[str, str]:
    m = re.search(rf"pub\s+fn\s+{fn}\s*\([^)]*\)[^{{]*\{{(.*?)\n    \}}", block, re.S)
    assert m, f"fn {fn} not found"
    return dict(re.findall(r"\.([a-z0-9_]+)\s*=>\s*\"([^\"]*)\"", m.group(1)))


def check_caption_enum_parity() -> None:
    """Settings ride the wire as strings: Kotlin CaptionStyle/CaptionColor must accept exactly
    what Zig SubtitleStyle/SubtitleColor emit, in the same order and with the same labels."""
    cfg_kt = (ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/CaptionConfig.kt").read_text(encoding="utf-8")
    types_zig = (ROOT / "client-tv/engine/src/core/types.zig").read_text(encoding="utf-8")
    pairs = [("CaptionStyle", "SubtitleStyle"), ("CaptionColor", "SubtitleColor")]
    for kt_name, zig_name in pairs:
        kt_block = re.search(rf"enum\s+class\s+{kt_name}\b.*?\)\s*\{{(.*?)companion\s+object(.*?)\n\}}", cfg_kt, re.S)
        assert kt_block, f"{kt_name} not found in CaptionConfig.kt"
        kt_entries = re.findall(
            r"\b[A-Z][A-Z0-9_]*\(\s*(?:wire\s*=\s*)?\"([^\"]+)\"\s*,\s*(?:label\s*=\s*)?\"([^\"]+)\"",
            kt_block.group(1),
        )
        assert kt_entries, f"No entries parsed for {kt_name}"
        zig_block = _zig_enum_block(types_zig, zig_name)
        zig_tags = re.findall(r"^\s{4}([a-z0-9_]+),\s*$", zig_block, re.M)
        zig_wire = _zig_switch_strings(zig_block, "wire")
        zig_label = _zig_switch_strings(zig_block, "label")
        zig_entries = [(zig_wire.get(t, f"<missing {t}>"), zig_label.get(t, f"<missing {t}>")) for t in zig_tags]
        if kt_entries != zig_entries:
            raise AssertionError(f"{kt_name}/{zig_name} mismatch: Kotlin={kt_entries} vs Zig={zig_entries}")
        # Legacy aliases accepted by fromWire must match on both sides.
        kt_alias = set(re.findall(r"\"([^\"]+)\"\s*->", kt_block.group(2)))
        from_wire = re.search(r"pub\s+fn\s+fromWire.*?\n    \}", zig_block, re.S)
        assert from_wire, f"{zig_name}.fromWire not found"
        zig_accept = set(re.findall(r"std\.mem\.eql\(u8,\s*s,\s*\"([^\"]+)\"\)", from_wire.group(0)))
        zig_alias = zig_accept - {w for w, _ in zig_entries}
        if kt_alias != zig_alias:
            raise AssertionError(f"{kt_name}/{zig_name} legacy alias mismatch: Kotlin={sorted(kt_alias)} vs Zig={sorted(zig_alias)}")
    print("  [ok] Caption enum parity: CaptionStyle/SubtitleStyle and CaptionColor/SubtitleColor wire + labels match Kotlin <-> Zig")


def extract_one(text: str, pattern: str, label: str) -> str:
    m = re.search(pattern, text)
    if not m:
        raise AssertionError(f"Could not extract {label}")
    return m.group(1)


def extract_unique(text: str, pattern: str, label: str) -> str:
    matches = re.findall(pattern, text)
    if not matches:
        raise AssertionError(f"Could not extract {label}")
    uniq = set(matches)
    if len(uniq) != 1:
        raise AssertionError(f"Conflicting values for {label}: {sorted(uniq)}")
    return matches[0]


def check_toolchain_pins() -> None:
    dockerfile = (ROOT / "Dockerfile").read_text(encoding="utf-8")
    release_yml = _read_release_text()
    ci_yml = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    rust_toolchain = (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8")
    cargo_toml = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    architecture_md = (ROOT / "docs/ARCHITECTURE.md").read_text(encoding="utf-8")
    build_zig = (ROOT / "client-tv/engine/build.zig").read_text(encoding="utf-8")
    build_zig_zon = (ROOT / "client-tv/engine/build.zig.zon").read_text(encoding="utf-8")
    gradle = (ROOT / "client-tv/android/app/build.gradle.kts").read_text(encoding="utf-8")
    manifest_xml = (ROOT / "client-tv/android/app/src/main/AndroidManifest.xml").read_text(encoding="utf-8")
    contributing = (ROOT / ".github/CONTRIBUTING.md").read_text(encoding="utf-8")
    android_readme = (ROOT / "client-tv/android/README.md").read_text(encoding="utf-8")

    def eq(name: str, values: dict[str, str]) -> None:
        uniq = set(values.values())
        if len(uniq) != 1:
            raise AssertionError(f"Toolchain pin drift for {name}: {values}")

    rust_ver = extract_one(ci_yml, r'RUST_VERSION:\s*"([^"]+)"', "ci.yml RUST_VERSION")
    eq("RUST_VERSION", {
        "Dockerfile": extract_one(dockerfile, r"ARG\s+RUST_VERSION=([^\s]+)", "Dockerfile RUST_VERSION"),
        "release.yml env": extract_one(release_yml, r'RUST_VERSION:\s*"([^"]+)"', "release.yml RUST_VERSION"),
        "ci.yml": rust_ver,
        "rust-toolchain.toml": extract_one(rust_toolchain, r'channel\s*=\s*"([^"]+)"', "rust-toolchain.toml channel"),
    })
    msrv = extract_one(cargo_toml, r'rust-version\s*=\s*"([^"]+)"', "Cargo.toml rust-version")
    if tuple(int(x) for x in msrv.split(".")) > tuple(int(x) for x in rust_ver.split(".")):
        raise AssertionError(f"Cargo.toml rust-version ({msrv}) exceeds pinned RUST_VERSION ({rust_ver})")
    # Verify architecture doc versions stay in sync with Cargo.toml and AndroidManifest.xml.
    eq("Architecture Wasmtime major", {
        "Cargo.toml": extract_one(cargo_toml, r'wasmtime\s*=\s*\{\s*version\s*=\s*"(\d+)"', "Cargo.toml wasmtime"),
        "docs/ARCHITECTURE.md": extract_unique(architecture_md, r"Wasmtime\s+v?([0-9]+(?:\.[0-9]+)*)", "docs/ARCHITECTURE.md Wasmtime version"),
    })
    eq("Architecture SQLite (rusqlite) version", {
        "Cargo.toml": extract_one(cargo_toml, r'rusqlite\s*=\s*\{\s*version\s*=\s*"([^"]+)"', "Cargo.toml rusqlite"),
        "docs/ARCHITECTURE.md": extract_unique(architecture_md, r"`rusqlite`\s+v?([0-9]+(?:\.[0-9]+)*)", "docs/ARCHITECTURE.md rusqlite version"),
    })
    cargo_lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    if 'name = "turso"' in cargo_lock or 'name = "turso_core"' in cargo_lock:
        raise AssertionError("Cargo.lock must not depend on turso/turso_core; velvet-db uses bundled rusqlite")
    gles_hex = int(extract_one(manifest_xml, r'glEsVersion="(0x[0-9a-fA-F]+)"', "AndroidManifest glEsVersion"), 16)
    gles_ver = f"{(gles_hex >> 16) & 0xFFFF}.{gles_hex & 0xFFFF}"
    eq("Architecture GLES floor", {
        "AndroidManifest.xml": gles_ver,
        "docs/ARCHITECTURE.md": extract_unique(architecture_md, r"(?:OpenGL ES|GLES)\s+v?([0-9]+(?:\.[0-9]+)*)", "docs/ARCHITECTURE.md GLES floor"),
    })
    # Verify release.yml passes RUST_VERSION into both Linux rustup-init and macOS/Windows rust-toolchain.
    for required_rust_ref in ('--default-toolchain "$RUST_VERSION"', "toolchain: ${{ env.RUST_VERSION }}"):
        if required_rust_ref not in release_yml:
            raise AssertionError(f"release.yml missing Rust version pin usage: {required_rust_ref!r}")
    for sha_var in ("RUSTUP_SHA256_X86_64", "RUSTUP_SHA256_AARCH64", "TRUSTED_SIGNING_CLIENT_SHA256"):
        digest = extract_one(release_yml, rf'{sha_var}:\s*"([^"]+)"', f"release.yml {sha_var}")
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise AssertionError(f"release.yml {sha_var} must be a 64-char lowercase hex SHA-256, got {digest!r}")
    # Only ci.yml's arm64 job downloads this archive, so there is no second copy to compare with.
    zig_arm_sha = extract_one(ci_yml, r'ZIG_SHA256_AARCH64:\s*"([^"]*)"', "ci.yml ZIG_SHA256_AARCH64")
    if not re.fullmatch(r"[0-9a-f]{64}", zig_arm_sha):
        raise AssertionError(f"ci.yml ZIG_SHA256_AARCH64 must be a 64-char lowercase hex SHA-256, got {zig_arm_sha!r}")
    for key, df_key in [
        ("MOONBIT_VERSION", "MOONBIT_VERSION"),
        ("MOONBIT_SHA256", "MOONBIT_SHA256_X86_64"),
        ("MOONBIT_CORE_SHA256", "MOONBIT_CORE_SHA256"),
        ("WASM_TOOLS_VERSION", "WASM_TOOLS_VERSION"),
        ("WASM_TOOLS_SHA256", "WASM_TOOLS_SHA256_X86_64"),
        ("WIT_BINDGEN_VERSION", "WIT_BINDGEN_VERSION"),
        ("WIT_BINDGEN_SHA256", "WIT_BINDGEN_SHA256_X86_64"),
    ]:
        eq(key, {
            "Dockerfile": extract_one(dockerfile, rf"ARG\s+{df_key}=([^\s]+)", f"Dockerfile {df_key}"),
            "release.yml": extract_one(release_yml, rf'{key}:\s*"([^"]+)"', f"release.yml {key}"),
            "ci.yml": extract_one(ci_yml, rf'{key}:\s*"([^"]+)"', f"ci.yml {key}"),
        })

    eq("ZIG_VERSION", {
        "release.yml": extract_one(release_yml, r'ZIG_VERSION:\s*"([^"]+)"', "release.yml ZIG_VERSION"),
        "ci.yml": extract_one(ci_yml, r'ZIG_VERSION:\s*"([^"]+)"', "ci.yml ZIG_VERSION"),
        "client-tv/engine/build.zig.zon": extract_one(build_zig_zon, r'\.minimum_zig_version\s*=\s*"([^"]+)"', "build.zig.zon minimum_zig_version"),
    })
    eq("ZIG_SHA256", {
        "release.yml": extract_one(release_yml, r'ZIG_SHA256:\s*"([^"]+)"', "release.yml ZIG_SHA256"),
        "ci.yml": extract_one(ci_yml, r'ZIG_SHA256:\s*"([^"]+)"', "ci.yml ZIG_SHA256"),
    })
    eq("ANDROID_NDK_VERSION", {
        "release.yml": extract_one(release_yml, r'ANDROID_NDK_VERSION:\s*"([^"]+)"', "release.yml NDK"),
        "ci.yml": extract_one(ci_yml, r'ANDROID_NDK_VERSION:\s*"([^"]+)"', "ci.yml NDK"),
        "build.zig": extract_one(build_zig, r'DEFAULT_NDK_VERSION\s*=\s*"([^"]+)"', "build.zig NDK"),
        "build.gradle.kts": extract_one(gradle, r'ndkVersion\s*=\s*"([^"]+)"', "gradle NDK"),
    })
    eq("ANDROID_BUILD_TOOLS", {
        "release.yml": extract_one(release_yml, r'ANDROID_BUILD_TOOLS:\s*"([^"]+)"', "release.yml build-tools"),
        "ci.yml": extract_one(ci_yml, r'ANDROID_BUILD_TOOLS:\s*"([^"]+)"', "ci.yml build-tools"),
        "build.gradle.kts": extract_one(gradle, r'buildToolsVersion\s*=\s*"([^"]+)"', "gradle build-tools"),
        ".github/CONTRIBUTING.md": extract_unique(contributing, r"build-tools;([0-9.]+)", ".github/CONTRIBUTING.md build-tools"),
        "client-tv/android/README.md": extract_unique(android_readme, r"build-tools;([0-9.]+)", "android README build-tools"),
    })
    compile_sdk = extract_unique(gradle, r"compileSdk\s*=\s*(\d+)", "gradle compileSdk")
    target_sdk = extract_unique(gradle, r"targetSdk\s*=\s*(\d+)", "gradle targetSdk")
    if int(target_sdk) > int(compile_sdk):
        raise AssertionError(f"targetSdk ({target_sdk}) exceeds compileSdk ({compile_sdk})")
    eq("ANDROID_COMPILE_SDK", {
        "release.yml": extract_unique(release_yml, r"platforms;android-(\d+)", "release.yml compileSdk"),
        "ci.yml": extract_unique(ci_yml, r"platforms;android-(\d+)", "ci.yml compileSdk"),
        "build.gradle.kts": compile_sdk,
        ".github/CONTRIBUTING.md": extract_unique(contributing, r"platforms;android-(\d+)", ".github/CONTRIBUTING.md compileSdk"),
        "client-tv/android/README.md": extract_unique(android_readme, r"platforms;android-(\d+)", "android README compileSdk"),
    })
    wf_files: list[tuple[str, str]] = [
        (".github/workflows/ci.yml", ci_yml),
        (".github/workflows/release.yml", release_yml),
    ]
    actions_dir = ROOT / ".github/actions"
    if actions_dir.is_dir():
        for action_yml in sorted(actions_dir.rglob("action.yml")):
            wf_files.append((str(action_yml.relative_to(ROOT)), action_yml.read_text(encoding="utf-8")))
    for wf_rel, wf_text in wf_files:
        for m in re.finditer(r"^\s*-?\s*uses:\s*([^\s#]+)", wf_text, re.M):
            ref = m.group(1)
            if ref.startswith("./.github/actions/"):
                if not (ROOT / ref.removeprefix("./") / "action.yml").is_file():
                    raise AssertionError(f"{wf_rel} references missing local composite action: {ref!r}")
                continue
            if not re.search(r"@[0-9a-f]{40}$", ref):
                raise AssertionError(f"{wf_rel} has non-40-char SHA pin in uses: {ref!r}")
    print("  [ok] Toolchain pins and 40-char workflow action SHAs agree across Dockerfile, release.yml, ci.yml, build.zig, and build.gradle.kts")


def check_web_font_budgets() -> None:
    # The static cuts the remote loads.
    loaded = {
        "fraunces-soft-semibold.woff2": 24 * 1024,
        "plus-jakarta-sans-regular.woff2": 16 * 1024,
        "plus-jakarta-sans-semibold.woff2": 16 * 1024,
        "plus-jakarta-sans-bold.woff2": 16 * 1024,
        "jetbrains-mono-medium.woff2": 24 * 1024,
        "noto-sans-regular.woff2": 32 * 1024,
        "noto-sans-medium.woff2": 32 * 1024,
        "noto-sans-bold.woff2": 32 * 1024,
    }
    # getvelvet.tv's variable fonts. They live in site/ so the Brain, which embeds web-remote/, never carries them.
    site_masters = {
        "fraunces-variable.woff2": 48 * 1024,
        "plus-jakarta-sans-variable.woff2": 40 * 1024,
        "jetbrains-mono-variable.woff2": 40 * 1024,
    }
    for fonts, budgets in (("web-remote/fonts", loaded), ("site/public/assets/fonts", site_masters)):
        shipped = {p.name: p.stat().st_size for p in (ROOT / fonts).glob("*.woff2")}
        if shipped.keys() != budgets.keys():
            raise AssertionError(
                f"{fonts}/*.woff2 must each have a budget: unbudgeted {sorted(shipped.keys() - budgets.keys())}, "
                f"missing {sorted(budgets.keys() - shipped.keys())}"
            )
        for name, size in shipped.items():
            if size >= budgets[name]:
                raise AssertionError(f"{fonts}/{name} is {size} bytes (budget < {budgets[name]} bytes)")
    faces = set(re.findall(r'url\("fonts/([^"]+)"\)', (ROOT / "web-remote/styles.css").read_text(encoding="utf-8")))
    if faces != loaded.keys():
        raise AssertionError(f"web-remote/styles.css loads {sorted(faces)}, expected {sorted(loaded)}")
    print(f"  [ok] {len(loaded)} web remote and {len(site_masters)} site fonts are within budget, and styles.css loads only the static cuts")


def check_goose_freshness() -> None:
    ranker_dir = ROOT / "crates/velvet-ranker"
    stale = [p for p in ("generated", "goose", "build.rs") if (ranker_dir / p).exists()]
    if stale:
        raise AssertionError(f"Stale Goose ranker artifacts must not coexist with pure-Rust ranker: {stale}")
    # Everything in the checkout but this file, which has to name them.
    gone = ("GOOSE-LICENSE", "velvet-ranker/generated", "velvet-ranker/goose")
    grep = subprocess.run(
        ["git", "grep", "--untracked", "-l", "-F", *(arg for name in gone for arg in ("-e", name)),
         "--", ".", ":(exclude)scripts/check-contracts.py"],
        cwd=ROOT, capture_output=True, text=True,
    )
    if grep.returncode not in (0, 1):  # 1: no match
        raise AssertionError(f"git grep failed: {grep.stderr.strip()}")
    if grep.stdout:
        raise AssertionError(f"Still referencing a removed {' or '.join(gone)}: {grep.stdout.split()}")
    print("  [ok] Pure-Rust velvet-ranker has no stale generated Goose C artifacts or references")


def _shell_commands(text: str) -> list[list[str]]:
    """The words of each line of `text`, with `\\` continuations joined."""
    commands = []
    for line in re.sub(r"\\\n\s*", " ", text).splitlines():
        try:
            commands.append(shlex.split(line, comments=True))
        except ValueError:  # part of a multi-line string or heredoc
            continue
    return commands


# Where release jobs build, download or generate files, relative to the directory of the step.
BUILD_OUTPUTS = ("dist/", "target/", "zig-out/", "out/homebrew/", "out/scoop/")


def check_packaged_files_exist() -> None:
    """Files copied from the checkout into the image or a release archive must exist.

    A missing one only fails the release itself. Not in the checkout, and so not checked,
    are `BUILD_OUTPUTS`, absolute and `$`-expanded paths. Any other path is, so that a
    copy from a removed directory fails here too.
    """
    sources: list[tuple[str, str]] = []
    dockerfile = (ROOT / "Dockerfile").read_text(encoding="utf-8")
    for words in _shell_commands(dockerfile):
        if words[:1] != ["COPY"] or any(w.startswith(("--from=", "<<")) for w in words):
            continue
        sources += [("Dockerfile", w) for w in words[1:-1] if not w.startswith("--")]
    in_dockerfile = len(sources)

    for job_name, job in _load_release_yaml()["jobs"].items():
        for step in job.get("steps", []):
            cwd = step.get("working-directory")
            for words in _shell_commands(step.get("run") or ""):
                if words[:1] == ["cp"]:
                    sources += [
                        (f"release.yml job {job_name}", f"{cwd}/{w}" if cwd and not w.startswith(("/", "$")) else w)
                        for w in words[1:-1]
                        if not w.startswith(("-", *BUILD_OUTPUTS))
                    ]
    if not in_dockerfile or len(sources) == in_dockerfile:
        raise AssertionError("Found no packaged repository files in Dockerfile or release.yml")

    missing = []
    checked = set()
    for where, src in sources:
        if "$" in src or src.startswith(("/", *BUILD_OUTPUTS)):
            continue
        checked.add(src)
        if not any(ROOT.glob(src.rstrip("/"))):
            missing.append(f"{where}: {src}")
    if missing:
        raise AssertionError(f"Packaged files missing from the repository: {missing}")
    for required in ("LICENSE", "docs/legal/LICENSE-MIT", "docs/legal/THIRD_PARTY_NOTICES.md"):
        if required not in checked:
            raise AssertionError(f"Packaging no longer copies {required}")
    print(f"  [ok] All {len(checked)} repository files packaged by Dockerfile and release.yml exist")


def check_discovery_catalog_parity() -> None:
    series_rs = (ROOT / "crates/velvet-brain/src/series.rs").read_text(encoding="utf-8")
    state_zig = (ROOT / "client-tv/engine/src/core/state.zig").read_text(encoding="utf-8")
    rs_block = re.search(r"fn build_discovery_catalog\(\)[^{]*\{(.*?)DiscoveryCatalog \{\s*categories", series_rs, re.S)
    assert rs_block, "build_discovery_catalog not found in series.rs"
    zig_block = re.search(r"const BUILTIN_CATEGORIES = \[_\]BuiltinCategory\{(.*?)\n\};", state_zig, re.S)
    assert zig_block, "BUILTIN_CATEGORIES not found in state.zig"
    # Only active rows count: a commented-out row must read as drift, not as a match.
    rs_body = strip_comments(rs_block.group(1))
    zig_body = strip_comments(zig_block.group(1))
    rs_cats = re.findall(r'\bcat\(\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)",?\s*\)', rs_body)
    zig_cats = re.findall(
        r'\.id = "([^"]+)",\s*\.label = "([^"]+)",\s*\.group = "([^"]+)",\s*\.section = "([^"]+)"',
        zig_body,
    )
    # Every row the parser can see must parse: a reformatted row can't silently drop out.
    rs_rows = len(re.findall(r"\bcat\(", rs_body))
    zig_rows = len(re.findall(r"\.\{\s*\.id\s*=", zig_body))
    if rs_rows != len(rs_cats) or zig_rows != len(zig_cats):
        raise AssertionError(
            f"Unparsed discovery catalog rows: series.rs {len(rs_cats)}/{rs_rows}, state.zig {len(zig_cats)}/{zig_rows}"
        )
    if not rs_cats or rs_cats != zig_cats:
        only_rs = [c for c in rs_cats if c not in zig_cats]
        only_zig = [c for c in zig_cats if c not in rs_cats]
        raise AssertionError(
            "Discovery catalog drift between series.rs and state.zig BUILTIN_CATEGORIES "
            f"(order or content): only in Rust={only_rs[:5]} only in Zig={only_zig[:5]}"
        )
    studios = sum(1 for c in rs_cats if c[2] == "studio")
    networks = sum(1 for c in rs_cats if c[2] == "network")
    print(f"  [ok] Discovery catalog parity: {len(rs_cats)} categories ({studios} studios, {networks} networks) match Rust <-> Zig")


def check_plugin_distribution() -> None:
    core = {"tmdb", "trakt", "anilist"}
    build = (ROOT / "plugins/build.sh").read_text()
    docker = (ROOT / "Dockerfile").read_text()
    release = _read_release_text()
    assert set(re.findall(r'^  "([\w-]+):[^"]*:prod:v[12]"$', build, re.M)) == core
    assert set(extract_one(docker, r"SHIPPED_PLUGINS=\(([^)]+)\)", "Docker plugins").split()) == core
    assert set(extract_one(release, r'SHIPPED_PLUGINS: "([^"]+)"', "release plugins").split()) == core
    print("  [ok] Core build, Docker, and release ship the same three plugins")


def check_nas_templates() -> None:
    """Check the shipped defaults, including the opt-in media mapping, without Docker."""
    docker = (ROOT / "Dockerfile").read_text(encoding="utf-8")
    compose = _load_yaml((ROOT / "docker-compose.yml").read_text(encoding="utf-8"))["services"]["velvet"]
    xml = (ROOT / "deploy/unraid/velvet-brain.xml").read_text(encoding="utf-8")
    scale = (ROOT / "deploy/truenas/velvet-brain.yaml").read_text(encoding="utf-8")
    image = "ghcr.io/getvelvet/velvet-brain:latest"

    def require(ok: bool, label: str) -> None:
        if not ok:
            raise AssertionError(f"NAS template contract failed: {label}")

    # Check comments too, without printing potentially sensitive matches in CI.
    for name, text in (("Unraid", xml), ("TrueNAS", scale)):
        require(not re.search(
            r"(?i)/(?:home|users)/|[a-z]:[\\/]users[\\/]|\b(?:secrets\.toml|admin\.token)\b|"
            r"(?:token|password|secret|api[_-]?key)\s*[:=]|https?://[^/\s]+@|-----BEGIN .*PRIVATE KEY|"
            r"\b(?:gh[pousr]_|github_pat_)\w+|\bbearer\s+\S+", text
        ), f"{name} personal path or credential")

    # UID/GID are build args and Compose substitutions. The entrypoint doesn't
    # switch users from environment variables inside a running container.
    runtime = docker.rsplit(" AS runtime\n", 1)[-1].replace("\\\n", "")
    for line in (
        "ARG VELVET_UID=1000", "ARG VELVET_GID=1000", "USER ${VELVET_UID}:${VELVET_GID}",
        'VOLUME ["/config", "/data"]', "EXPOSE 7420/tcp",
    ):
        require(line in runtime.splitlines(), f"Dockerfile {line}")
    runtime_env = dict(
        assignment.split("=", 1)
        for line in runtime.splitlines() if line.startswith("ENV ")
        for assignment in shlex.split(line)[1:]
    )
    for key, value in {
        "VELVET_BIND_ADDR": "0.0.0.0:7420",
        "VELVET_DATA_DIR": "/data",
        "VELVET_HEALTH_URL": "http://127.0.0.1:7420/health",
    }.items():
        require(runtime_env.get(key) == value, f"Dockerfile {key}")
    require(re.search(r'(?m)^HEALTHCHECK .*CMD curl .*"\$VELVET_HEALTH_URL"', runtime) is not None,
            "Dockerfile inherited healthcheck")
    require(compose["image"] == "${VELVET_IMAGE:-" + image + "}", "Compose default image")
    require(compose["user"] == "${VELVET_UID:-1000}:${VELVET_GID:-1000}", "Compose user")
    require(compose["volumes"] == ["./config:/config", "./data:/data"], "Compose writable mounts")
    require(compose["network_mode"] == "host" and compose["restart"] == "unless-stopped", "Compose network/restart")
    log_filter = "velvet_brain=info,tower_http=info"
    require(compose["environment"] == {"RUST_LOG": "${RUST_LOG:-" + log_filter + "}"}, "Compose environment")
    require("healthcheck" not in compose, "Compose must inherit the image healthcheck")

    root = ET.fromstring(xml)
    require(root.tag == "Container" and root.get("version") == "2", "Unraid Container version")
    icon = "assets/brand/velvet-icon-1024.png"
    require((ROOT / icon).is_file(), "Unraid icon asset")
    for tag, value in {
        "Name": compose["container_name"], "Repository": image, "Network": compose["network_mode"],
        "Privileged": "false", "ExtraParams": "--user=99:100", "WebUI": "http://[IP]:7420/remote#setup",
        "TemplateURL": "https://raw.githubusercontent.com/getvelvet/velvet/master/deploy/unraid/velvet-brain.xml",
        "Registry": "https://github.com/getvelvet/velvet/pkgs/container/velvet-brain",
        "Icon": f"https://raw.githubusercontent.com/getvelvet/velvet/master/{icon}",
    }.items():
        require([node.text for node in root.findall(tag)] == [value], f"Unraid {tag}")
    for node in root.findall("PostArgs"):
        require(not "".join(node.itertext()).strip(), "Unraid PostArgs must be empty")
    require(len(root.findall("Config")) == 3, "Unraid expected only three path mappings")
    for target, source, mode in (
        ("/config", "/mnt/user/appdata/velvet-brain", "rw"),
        ("/data", "/mnt/user/appdata/velvet-brain-data", "rw"),
        ("/media", "", "ro"),
    ):
        path = root.find(f"Config[@Target='{target}']")
        require(path is not None and path.get("Type") == "Path" and path.get("Mode") == mode
                and path.get("Required") == ("true" if source else "false")
                and path.get("Default") == source and (path.text or "") == source, f"Unraid {target}")

    # Install via YAML uses literal defaults instead of Compose substitutions.
    # Reject extra services, build contexts, credentials and healthcheck overrides.
    expected = {key: compose[key] for key in ("container_name", "network_mode", "restart")}
    expected["image"] = image
    expected["user"] = "568:568"
    expected["environment"] = {"RUST_LOG": log_filter}
    expected["volumes"] = [
        {"type": "bind", "source": f"/mnt/tank/apps/velvet-brain/{name}", "target": f"/{name}",
         "bind": {"create_host_path": False}}
        for name in ("config", "data")
    ]
    app = _load_yaml(scale)
    service = app["services"]["velvet"]
    for key, value in expected.items():
        require(service.get(key) == value, f"TrueNAS {key}")
    require(app == {"services": {"velvet": expected}}, "unexpected TrueNAS fields")
    # Enable the commented bind and its indented fields, leaving prose alone.
    enabled = re.sub(r"(?m)^( +)# (?=- type: bind$|  )", r"\1", scale)
    expected["volumes"].append({
        "type": "bind", "source": "/mnt/tank/media", "target": "/media",
        "read_only": True, "bind": {"create_host_path": False},
    })
    require(_load_yaml(enabled) == {"services": {"velvet": expected}}, "TrueNAS optional read-only /media")
    print("  [ok] Unraid and TrueNAS templates match Dockerfile and Compose, including optional read-only media")


def check_art_container_parity() -> None:
    rs_etc2 = (ROOT / "crates/velvet-artwork/src/etc2.rs").read_text(encoding="utf-8")
    rs_art_lib = (ROOT / "crates/velvet-artwork/src/lib.rs").read_text(encoding="utf-8")
    zig_tex = (ROOT / "client-tv/engine/src/render/textures.zig").read_text(encoding="utf-8")
    kt_etc2 = (ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/Etc2Art.kt").read_text(encoding="utf-8")

    def eq(name: str, values: dict[str, str]) -> None:
        if len(set(values.values())) != 1:
            raise AssertionError(f"VET2 container parity drift for {name}: {values}")

    zig_magic_chars = re.search(
        r"pub\s+const\s+ETC2_MAGIC\s*:\s*\[4\]u8\s*=\s*\.\{\s*'([^']+)'\s*,\s*'([^']+)'\s*,\s*'([^']+)'\s*,\s*'([^']+)'\s*\}",
        zig_tex,
    )
    assert zig_magic_chars, "ETC2_MAGIC not found in textures.zig"
    eq("ETC2_MAGIC", {
        "etc2.rs": extract_one(rs_etc2, r'pub\s+const\s+ETC2_MAGIC:\s*\[u8;\s*4\]\s*=\s*\*b"([^"]+)"', "etc2.rs ETC2_MAGIC"),
        "textures.zig": "".join(zig_magic_chars.groups()),
        "Etc2Art.kt": extract_one(kt_etc2, r'const\s+val\s+ETC2_MAGIC\s*=\s*"([^"]+)"', "Etc2Art.kt ETC2_MAGIC"),
    })
    eq("ETC2_CONTAINER_VERSION", {
        "etc2.rs": extract_one(rs_etc2, r"pub\s+const\s+ETC2_CONTAINER_VERSION:\s*u8\s*=\s*(\d+)", "etc2.rs version"),
        "textures.zig": extract_one(zig_tex, r"pub\s+const\s+ETC2_CONTAINER_VERSION:\s*u8\s*=\s*(\d+)", "textures.zig version"),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+ETC2_CONTAINER_VERSION\s*=\s*(\d+)", "Etc2Art.kt version"),
    })
    eq("ETC2_FORMAT_RGB8_ETC2", {
        "etc2.rs": extract_one(rs_etc2, r"pub\s+const\s+ETC2_FORMAT_RGB8_ETC2:\s*u8\s*=\s*(\d+)", "etc2.rs format id"),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+ETC2_FORMAT_RGB8_ETC2\s*=\s*(\d+)", "Etc2Art.kt format id"),
    })
    eq("ETC2_HEADER_BYTES", {
        "etc2.rs": extract_one(rs_etc2, r"pub\s+const\s+ETC2_HEADER_BYTES:\s*usize\s*=\s*(\d+)", "etc2.rs header bytes"),
        "textures.zig": extract_one(zig_tex, r"pub\s+const\s+ETC2_HEADER_BYTES:\s*usize\s*=\s*(\d+)", "textures.zig header bytes"),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+ETC2_HEADER_BYTES\s*=\s*(\d+)", "Etc2Art.kt header bytes"),
    })
    eq("GL_COMPRESSED_RGB8_ETC2", {
        "etc2.rs": extract_one(rs_etc2, r"pub\s+const\s+GL_COMPRESSED_RGB8_ETC2:\s*u32\s*=\s*(0x[0-9a-fA-F]+)", "etc2.rs gl format").lower(),
        "textures.zig": extract_one(zig_tex, r"pub\s+const\s+GL_COMPRESSED_RGB8_ETC2:\s*i32\s*=\s*(0x[0-9a-fA-F]+)", "textures.zig gl format").lower(),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+GL_COMPRESSED_RGB8_ETC2\s*=\s*(0x[0-9a-fA-F]+)", "Etc2Art.kt gl format").lower(),
    })
    eq("COMPRESSED_FORMAT_BIT_ETC2_RGB8", {
        "textures.zig": extract_one(zig_tex, r"pub\s+const\s+COMPRESSED_FORMAT_BIT_ETC2_RGB8:\s*i32\s*=\s*(\d+)", "textures.zig format bit"),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+COMPRESSED_FORMAT_BIT_ETC2_RGB8\s*=\s*(\d+)", "Etc2Art.kt format bit"),
    })
    eq("MAX_TEXTURE_EDGE", {
        "lib.rs": extract_one(rs_art_lib, r"pub\s+const\s+MAX_ARTWORK_DIMENSION:\s*u32\s*=\s*(\d+)", "lib.rs MAX_ARTWORK_DIMENSION"),
        "textures.zig": extract_one(zig_tex, r"pub\s+const\s+MAX_TEXTURE_EDGE:\s*i32\s*=\s*(\d+)", "textures.zig MAX_TEXTURE_EDGE"),
        "Etc2Art.kt": extract_one(kt_etc2, r"const\s+val\s+MAX_TEXTURE_EDGE\s*=\s*(\d+)", "Etc2Art.kt MAX_TEXTURE_EDGE"),
    })
    print("  [ok] VET2 art container parity: magic, version, format, header, bitmask, edge limit, and GL_COMPRESSED_RGB8_ETC2 match Rust <-> Zig <-> Kotlin")


def check_android_signing_contract() -> None:
    release = _read_release_text()
    required = [
        "secrets.ANDROID_KEYSTORE_BASE64",
        "secrets.ANDROID_KEYSTORE_PASSWORD",
        "secrets.ANDROID_KEY_ALIAS",
        "secrets.ANDROID_KEY_PASSWORD",
        "vars.ANDROID_RELEASE_CERT_SHA256",
        "Refusing to publish an APK signed with an ephemeral key",
        "ANDROID_RELEASE_CERT_SHA256 must be configured when publishing",
        "--ks-pass env:KS_PASS",
        "--key-pass env:KEY_PASS",
        'zipalign" -P 16 -f 4',
        'zipalign" -c -P 16 4',
    ]
    missing = [tok for tok in required if tok not in release]
    if missing:
        raise AssertionError(f".github/workflows/release.yml missing Android signing contract tokens: {missing}")
    print("  [ok] Android release signing contract: secrets, env-based passwords, fail-closed publish pin, and 16KB zipalign intact")


@functools.lru_cache(maxsize=1)
def _read_release_text() -> str:
    return (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")


def _load_yaml(text: str) -> dict:
    try:
        import yaml  # type: ignore[import-not-found]
    except ImportError as exc:
        raise SystemExit(
            "error: PyYAML is required by scripts/check-contracts.py to verify Compose and release YAML.\n"
            "  Install it with one of:\n"
            "    python3 -m pip install pyyaml\n"
            "    sudo apt install python3-yaml     # Debian/Ubuntu\n"
            "    sudo pacman -S python-yaml        # Arch\n"
            "    brew install pyyaml               # macOS"
        ) from exc
    return yaml.safe_load(text)


@functools.lru_cache(maxsize=1)
def _load_release_yaml() -> dict:
    return _load_yaml(_read_release_text())


def _required_conditions(job: dict) -> set[str]:
    """Conditions a job's `if:` always requires: its `&&` terms outside parentheses."""
    expr = " ".join(str(job.get("if") or "").split())
    depth = 0
    outer = ""
    for ch in expr:
        depth -= ch == ")"
        outer += ch if depth == 0 else " "
        depth += ch == "("
    # `&&` binds tighter than `||`, so an outer `||` makes every term optional.
    if "||" in outer:
        return set()
    return {term.strip() for term in outer.split("&&")}


def _step_by_name(job: dict, name: str) -> dict:
    for step in job.get("steps", []):
        if step.get("name") == name:
            return step
    raise AssertionError(f"step {name!r} not found in job")


# GitHub-hosted labels. Any other label, group, or expression counts as self-hosted, because a job
# can reach a self-hosted runner through a custom label without naming `self-hosted`.
_HOSTED_RUNNER_RE = re.compile(r"(?:ubuntu|windows|macos)-(?:latest|\d+(?:\.\d+)?)(?:-(?:arm|intel|large|xlarge))?")
# Only a run on a `v*` tag may select the self-hosted runner, whose own pre-job hook also refuses every
# other ref. Matched exactly, so any other expression that could reach the runner is rejected.
_SELF_HOSTED_RELEASE_RUNS_ON = (
    "${{ fromJSON(startsWith(github.ref, 'refs/tags/v') "
    """&& '["self-hosted","macOS","ARM64","velvet-release-macos"]' || '"macos-15"') }}"""
)
_SELF_HOSTED_RELEASE_JOBS = {
    "verify-macos": "release-macos-build",
    "brain-macos": "release-macos-build",
    "sign-macos": "release-signing",
}


def _uses_hosted_runner(job: dict) -> bool:
    """True only if every runner the job can select is a known GitHub-hosted one."""
    runs_on = job.get("runs-on")
    if not isinstance(runs_on, str):
        return False
    m = re.fullmatch(r"\$\{\{\s*matrix\.([\w-]+)\s*\}\}", runs_on)
    if not m:
        return bool(_HOSTED_RUNNER_RE.fullmatch(runs_on))
    matrix = (job.get("strategy") or {}).get("matrix")
    if not isinstance(matrix, dict):
        return False
    values = matrix.get(m.group(1), [])
    include = matrix.get("include", [])
    if not isinstance(values, list) or not isinstance(include, list):
        return False
    # An `include` entry without the key runs on whatever `values` holds, or on nothing valid.
    labels = values + [entry[m.group(1)] for entry in include if m.group(1) in entry]
    return bool(labels) and all(isinstance(v, str) and _HOSTED_RUNNER_RE.fullmatch(v) for v in labels)


def check_self_hosted_runner_isolation() -> None:
    """The self-hosted runner is a persistent machine: pull request code must never reach it."""
    workflow_dir = ROOT / ".github/workflows"
    for path in sorted([*workflow_dir.glob("*.yml"), *workflow_dir.glob("*.yaml")]):
        wf = _load_yaml(path.read_text(encoding="utf-8"))
        for job_name, job in wf["jobs"].items():
            where = f"{path.name} job {job_name!r}"
            if "uses" in job:
                # A local reusable workflow is checked as its own file.
                if not re.fullmatch(r"\./\.github/workflows/[\w.-]+\.ya?ml", str(job["uses"])):
                    raise AssertionError(f"{where} may only call a reusable workflow directly inside .github/workflows, got {job['uses']!r}")
                continue
            if _uses_hosted_runner(job):
                continue
            runs_on = job.get("runs-on")
            if path.name != "release.yml":
                raise AssertionError(f"{where} must use a GitHub-hosted runner; only release.yml may use self-hosted, got {runs_on!r}")
            if job_name not in _SELF_HOSTED_RELEASE_JOBS:
                raise AssertionError(
                    f"{where} must use a GitHub-hosted runner; only {sorted(_SELF_HOSTED_RELEASE_JOBS)} may use self-hosted, got {runs_on!r}"
                )

    wf = _load_release_yaml()
    # PyYAML reads the bare key `on` as the boolean True.
    triggers = wf.get("on", wf.get(True))
    if not isinstance(triggers, dict) or set(triggers) != {"push", "workflow_dispatch"} or triggers["push"] != {"tags": ["v*"]}:
        raise AssertionError(f"release.yml may only be triggered by v* tags and workflow_dispatch, got {triggers!r}")
    for job_name, expected_env in _SELF_HOSTED_RELEASE_JOBS.items():
        job = wf["jobs"][job_name]
        runs_on = job.get("runs-on")
        if runs_on != _SELF_HOSTED_RELEASE_RUNS_ON:
            raise AssertionError(f"{job_name} must use the tag-guarded runner {_SELF_HOSTED_RELEASE_RUNS_ON!r}, got {runs_on!r}")
        if job.get("environment") != expected_env:
            raise AssertionError(f"{job_name} must use environment {expected_env!r}, got {job.get('environment')!r}")
        if job.get("permissions") != {"contents": "read"}:
            raise AssertionError(f"{job_name} must only have `contents: read`, got {job.get('permissions')!r}")
        if expected_env == "release-macos-build" and re.search(r"\bsecrets\b", json.dumps(job)):
            raise AssertionError(f"{job_name} runs third-party build code and must not reference secrets")

        # Nothing may leak into the next run, or out of the job into the owner's account.
        steps = job["steps"]
        checkout = [s.get("with") or {} for s in steps if str(s.get("uses", "")).startswith("actions/checkout@")]
        if len(checkout) != 1 or checkout[0].get("clean") is not True or checkout[0].get("persist-credentials") is not False:
            raise AssertionError(f"{job_name} must check out once with `clean: true` and `persist-credentials: false`")
        rust_at = [i for i, s in enumerate(steps) if str(s.get("uses", "")).startswith("dtolnay/rust-toolchain@")]
        if rust_at:
            before = "\n".join(s.get("run", "") for s in steps[: rust_at[0]])
            for tok in ("RUSTUP_HOME=$RUNNER_TEMP/", "CARGO_HOME=$RUNNER_TEMP/"):
                if tok not in before:
                    raise AssertionError(f"{job_name} must set {tok!r} before rust-toolchain, which changes the rustup default")
    print("  [ok] Self-hosted runner isolation: 3 release.yml jobs, v* tags only, protected environments, no pull request triggers")


def check_macos_signing_contract() -> None:
    release = _read_release_text()
    wf = _load_release_yaml()
    jobs = wf["jobs"]

    # Signing must be isolated from cargo build inside `environment: release-signing`.
    for build_name in ("brain", "brain-macos"):
        brain_job = jobs[build_name]
        brain_text = json.dumps(brain_job)
        for leaked in ("APPLE_CERT_P12", "APPLE_NOTARY_KEY", "WINDOWS_CERT", "AZURE_CLIENT_ID"):
            if leaked in brain_text:
                raise AssertionError(f"build job {build_name!r} must not reference signing secret {leaked!r}")
        if "id-token" in (brain_job.get("permissions") or {}):
            raise AssertionError(f"build job {build_name!r} must not request id-token permission")
    for target in ("aarch64-apple-darwin", "x86_64-apple-darwin"):
        if f'"unsigned-{target}"' not in json.dumps(jobs["brain-macos"]):
            raise AssertionError(f"brain-macos must upload the artifact sign-macos downloads: unsigned-{target}")

    # The release Mac has Homebrew, so linkage must be checked before the binaries leave the job.
    build_job = jobs["brain-macos"]
    build_steps = build_job["steps"]
    macho_step = _step_by_name(build_job, "Verify Mach-O ABI (system dylibs, no LC_RPATH, minos)")
    if "if" in macho_step or "continue-on-error" in macho_step:
        raise AssertionError("brain-macos Mach-O ABI step must always run and must fail the job")
    if (build_job.get("env") or {}).get("MACOSX_DEPLOYMENT_TARGET") != "11.0":
        raise AssertionError("brain-macos must set MACOSX_DEPLOYMENT_TARGET to '11.0'")
    macho_run = macho_step.get("run") or ""
    for tok in (
        '"$MACOSX_DEPLOYMENT_TARGET"',
        'otool("-L", binary)',
        'otool("-l", binary)',
        '("/usr/lib/", "/System/Library/")',
        "LC_RPATH",
        "LC_BUILD_VERSION",
        "target/aarch64-apple-darwin/release/velvet-brain",
        "target/x86_64-apple-darwin/release/velvet-brain",
    ):
        if tok not in macho_run:
            raise AssertionError(f"brain-macos Mach-O ABI step missing contract token: {tok!r}")
    first_upload = next(i for i, s in enumerate(build_steps) if str(s.get("uses", "")).startswith("actions/upload-artifact@"))
    if not build_steps.index(_step_by_name(build_job, "Build")) < build_steps.index(macho_step) < first_upload:
        raise AssertionError("brain-macos must verify the Mach-O ABI after Build and before any upload")

    mac_job = jobs["sign-macos"]
    if mac_job.get("environment") != "release-signing":
        raise AssertionError(f"sign-macos must use environment 'release-signing', got {mac_job.get('environment')!r}")
    if mac_job.get("if") != (
        "needs.meta.outputs.run_full == 'true' && needs.verify-macos.result == 'success' "
        "&& needs.brain-macos.result == 'success'"
    ):
        raise AssertionError(f"unexpected sign-macos condition: {mac_job.get('if')!r}")

    sign_step = _step_by_name(mac_job, "Sign (macOS)")
    smoke_step = _step_by_name(mac_job, "Smoke test (boot + /health)")
    notary_step = _step_by_name(mac_job, "Notarize (macOS)")
    pkg_step = _step_by_name(mac_job, "Package")
    steps_list = mac_job["steps"]
    order = [steps_list.index(s) for s in (sign_step, smoke_step, notary_step, pkg_step)]
    if order != sorted(order):
        raise AssertionError("sign-macos step ordering must be Sign (macOS) < Smoke test < Notarize (macOS) < Package")

    sign_blob = json.dumps(sign_step) + "\n" + (sign_step.get("run") or "")
    notary_blob = json.dumps(notary_step) + "\n" + (notary_step.get("run") or "")
    for tok in (
        "secrets.APPLE_CERT_P12_BASE64",
        "secrets.APPLE_CERT_P12_PASSWORD",
        "secrets.APPLE_NOTARY_KEY_BASE64",
        "secrets.APPLE_NOTARY_KEY_ID",
        "secrets.APPLE_NOTARY_ISSUER_ID",
        "vars.APPLE_TEAM_ID",
        "--options runtime",
        "--timestamp",
        "packaging/macos/entitlements.plist",
        "set-key-partition-list",
        "delete-keychain",
    ):
        if tok not in sign_blob:
            raise AssertionError(f"sign-macos 'Sign (macOS)' step missing contract token: {tok!r}")
    for tok in ("xcrun notarytool submit", '--key "$work/AuthKey.p8"', '"Accepted"'):
        if tok not in notary_blob:
            raise AssertionError(f"sign-macos 'Notarize (macOS)' step missing contract token: {tok!r}")

    if re.search(r"\b(?:set\s+-[a-z]*x|bash\s+-[a-z]*x|set\s+-o\s+xtrace)\b", release):
        raise AssertionError(".github/workflows/release.yml must never enable shell xtrace (set -x)")
    for forbidden in ("--apple-id", "codesign --deep"):
        if forbidden in release:
            raise AssertionError(f".github/workflows/release.yml contains forbidden macOS signing token: {forbidden!r}")
    if re.search(r"notarytool[^\n]*--password", release):
        raise AssertionError(".github/workflows/release.yml must use App Store Connect API key, never notarytool --password")

    sign_run = sign_step.get("run") or ""
    for m in re.finditer(r"codesign\s+--force[^\n]*(?:\\\n[^\n]*)*", sign_run):
        cmd = m.group(0)
        if "--options runtime" not in cmd:
            raise AssertionError(f"macOS codesign --force without --options runtime: {cmd!r}")

    # The runner has an owner who is logged in: only ever touch the temporary keychain, and always
    # keep the owner's keychains on the search list.
    for forbidden in ("default-keychain", "login-keychain", "login.keychain", "softwareupdate"):
        if forbidden in json.dumps(mac_job):
            raise AssertionError(f"sign-macos must not touch the runner owner's setup: {forbidden!r}")
    mac_lines = [
        line.strip()
        for step in steps_list
        for line in (step.get("run") or "").splitlines()
        if not line.lstrip().startswith("#")
    ]
    for line in mac_lines:
        if re.search(r"security\s+(?:create-keychain|delete-keychain|unlock-keychain|set-keychain-settings|set-key-partition-list)\b", line) and '"$kc"' not in line:
            raise AssertionError(f"sign-macos keychain command must name the temporary keychain: {line!r}")
        if re.search(r"security\s+list-keychains\b.*\s-s\b", line) and not ('"${orig_kcs[@]}"' in line or '"${keep[@]}"' in line):
            raise AssertionError(f"sign-macos must keep the owner's keychains on the search list: {line!r}")
        if re.search(r"<\(\s*security\b", line):
            raise AssertionError(f"sign-macos must not read `security` through process substitution, which hides its exit status: {line!r}")
        # A looser pattern could drop or delete one of the owner's keychains.
        if re.search(r"velvet-signing\\?\.keychain-db", line) and line not in (
            'kc="$work/velvet-signing.keychain-db"',
            r'''[[ "$1" == "$temp_root/macsign."* && "${1#"$temp_root/macsign."}" =~ ^[^/]+/velvet-signing\.keychain-db$ ]]''',
        ):
            raise AssertionError(f"sign-macos may only match signing keychains under the runner's temp directory: {line!r}")
    # macOS bash 3.2 skips the EXIT trap when a cancelled run signals it, unless INT and TERM exit.
    for step in (sign_step, smoke_step, notary_step):
        run_lines = [line.strip() for line in (step.get("run") or "").splitlines()]
        exit_traps = [line for line in run_lines if re.fullmatch(r"trap .+ EXIT", line)]
        if len(exit_traps) != 1 or "trap 'exit 130' INT" not in run_lines or "trap 'exit 143' TERM" not in run_lines:
            raise AssertionError(f"sign-macos {step['name']!r} must clean up in an EXIT trap that INT and TERM also reach")
    smoke_run = smoke_step.get("run") or ""
    for tok in ("--json --bind 127.0.0.1:0 ", "-u XDG_CONFIG_HOME -u XDG_DATA_HOME", 'mktemp -d "$RUNNER_TEMP/smoke.XXXXXX"'):
        if tok not in smoke_run:
            raise AssertionError(f"sign-macos smoke test missing contract token: {tok!r}")
    last_step = steps_list[-1]
    if last_step.get("name") != "Remove any leftover signing files" or last_step.get("if") != "always()":
        raise AssertionError("sign-macos must end with an `if: always()` step that removes leftover signing files")
    cleanup = re.search(r"cleanup\(\) \{\n(.*?)\n\}", sign_run, re.S)
    if not cleanup or "trap cleanup EXIT" not in sign_run:
        raise AssertionError("sign-macos 'Sign (macOS)' must clean up in an EXIT trap")
    for tok in ('security list-keychains -d user -s "${orig_kcs[@]}"', 'security delete-keychain "$kc"'):
        if tok not in cleanup.group(1):
            raise AssertionError(f"sign-macos cleanup trap missing {tok!r}")
    if not 0 <= sign_run.find("trap cleanup EXIT") < sign_run.find("security create-keychain"):
        raise AssertionError("sign-macos must install its cleanup trap before it creates a keychain")
    if (mac_job.get("strategy") or {}).get("max-parallel") != 1:
        raise AssertionError("sign-macos legs share one keychain search list and must set max-parallel: 1")

    ent_path = ROOT / "packaging/macos/entitlements.plist"
    actual_ent = plistlib.loads(ent_path.read_bytes())
    expected_ent = {"com.apple.security.cs.allow-unsigned-executable-memory": True}
    if actual_ent != expected_ent:
        raise AssertionError(f"{ent_path} must contain exactly {expected_ent}, got {actual_ent}")
    print("  [ok] macOS release signing contract: isolated release-signing job, Developer ID + notarytool API key, minimal Wasmtime entitlements intact")


def check_windows_signing_contract() -> None:
    wf = _load_release_yaml()
    win_job = wf["jobs"]["sign-windows"]
    if win_job.get("environment") != "release-signing":
        raise AssertionError(f"sign-windows must use environment 'release-signing', got {win_job.get('environment')!r}")
    if (win_job.get("permissions") or {}).get("id-token") != "write":
        raise AssertionError("sign-windows must set permissions.id-token: write for Azure OIDC")
    if win_job.get("if") != "needs.meta.outputs.run_full == 'true'":
        raise AssertionError(f"unexpected sign-windows condition: {win_job.get('if')!r}")

    sign_step = _step_by_name(win_job, "Sign (Windows)")
    smoke_step = _step_by_name(win_job, "Smoke test (boot + /health)")
    pkg_step = _step_by_name(win_job, "Package")
    steps_list = win_job["steps"]
    order = [steps_list.index(s) for s in (sign_step, smoke_step, pkg_step)]
    if order != sorted(order):
        raise AssertionError("sign-windows step ordering must be Sign (Windows) < Smoke test < Package")

    sign_run = sign_step.get("run") or ""
    sign_blob = json.dumps(sign_step) + "\n" + sign_run
    required = [
        "secrets.WINDOWS_CERT_BASE64",
        "secrets.WINDOWS_CERT_PASSWORD",
        "secrets.AZURE_CLIENT_ID",
        "secrets.AZURE_TENANT_ID",
        "vars.ARTIFACT_SIGNING_ENDPOINT",
        "vars.ARTIFACT_SIGNING_ACCOUNT",
        "vars.ARTIFACT_SIGNING_PROFILE",
        "vars.WINDOWS_SIGNER_SUBJECT",
        "vars.WINDOWS_TIMESTAMP_URL",
        "/fd SHA256",
        "/td SHA256",
        "/tr ",
        "/sha1 ",
        "/dlib ",
        "verify /pa /v",
        "Get-AuthenticodeSignature",
        "TimeStamperCertificate",
        "-DeleteKey",
        "ZipFile]::ExtractToDirectory",
        "velvet-brain.exe",
        "velvet-brainw.exe",
    ]
    missing = [tok for tok in required if tok not in sign_blob]
    if missing:
        raise AssertionError(f"sign-windows 'Sign (Windows)' step missing contract tokens: {missing}")
    if "Expand-Archive" in sign_run:
        raise AssertionError("sign-windows must not call Expand-Archive on .nupkg (use ZipFile::ExtractToDirectory)")
    for line in sign_run.splitlines():
        if "signtool" in line.lower() and re.search(r"\s/(?:p|f)\s", line, re.I):
            raise AssertionError(f"signtool command must never pass /p or /f on argv: {line.strip()!r}")
    print("  [ok] Windows release signing contract: isolated release-signing OIDC job, ZipFile .nupkg extract, multi-cert PFX + Azure signing intact")


def check_linux_abi_and_packaging_contract() -> None:
    release = _read_release_text()
    wf = _load_release_yaml()
    jobs = wf["jobs"]
    install_sh = (ROOT / "site/src/install-sh.ts").read_text(encoding="utf-8")
    install_ps1 = (ROOT / "site/src/install-ps1.ts").read_text(encoding="utf-8")
    update_rs = (ROOT / "crates/velvet-brain/src/cli/update.rs").read_text(encoding="utf-8")
    agent_setup = (ROOT / "docs/AGENT-SETUP.md").read_text(encoding="utf-8")
    gen_py = (ROOT / "packaging/generate-manifests.py").read_text(encoding="utf-8")

    # Meta tag regex must agree with packaging/generate-manifests.py CANONICAL_TAG_PATTERN.
    meta_run = jobs["meta"]["steps"][0]["run"]
    meta_tag_re = extract_one(meta_run, r"tag_re='([^']+)'", "release.yml meta tag_re")
    gen_tag_block = re.search(r"CANONICAL_TAG_PATTERN\s*=\s*\((.*?)\n\)", gen_py, re.S)
    assert gen_tag_block, "Could not extract generate-manifests.py CANONICAL_TAG_PATTERN"
    gen_tag_re = "".join(re.findall(r'r"([^"]+)"', gen_tag_block.group(1)))
    if meta_tag_re != gen_tag_re:
        raise AssertionError(f"Tag regex drift: meta={meta_tag_re!r} vs generate-manifests.py={gen_tag_re!r}")

    glibc_floor = extract_one(release, r'LINUX_GLIBC_FLOOR:\s*"([^"]+)"', "release.yml LINUX_GLIBC_FLOOR")
    if glibc_floor != "2.28":
        raise AssertionError(f"Expected LINUX_GLIBC_FLOOR '2.28', got {glibc_floor!r}")
    for arch in ("x86_64", "aarch64"):
        pat = rf"container:\s*quay\.io/pypa/manylinux_2_28_{arch}@sha256:[0-9a-f]{{64}}"
        if not re.search(pat, release):
            raise AssertionError(f"release.yml missing digest-pinned manylinux_2_28_{arch} container")

    elf_step = _step_by_name(jobs["brain"], "Verify Linux ELF ABI (glibc <= ${{ env.LINUX_GLIBC_FLOOR }})")
    if elf_step.get("if") != "runner.os == 'Linux'":
        raise AssertionError(f"unexpected ELF ABI check condition: {elf_step.get('if')!r}")
    if "packaging/check-elf-abi.py" not in (elf_step.get("run") or ""):
        raise AssertionError("Linux ELF ABI step must invoke packaging/check-elf-abi.py")
    if not re.search(r"alpine:3\.21@sha256:[0-9a-f]{64}", json.dumps(jobs["brain-musl"])):
        raise AssertionError("brain-musl Alpine smoke image must be digest-pinned")

    doc_glibc = set(re.findall(r"glibc\s*(?:>=|≥)\s*([0-9]+\.[0-9]+)", agent_setup))
    if doc_glibc != {glibc_floor}:
        raise AssertionError(f"docs/AGENT-SETUP.md glibc floor {sorted(doc_glibc)} != release.yml {glibc_floor}")

    # Homebrew tap-push safety guards on the actual job node.
    # `always()` is required because `release` depends on optional skipped jobs (`docker-source`),
    # which causes GitHub Actions' implicit `success()` to skip downstream jobs unless `always()`
    # plus explicit `needs.meta.result == 'success' && needs.release.result == 'success'` is used.
    expected_tap_if = (
        "always() && needs.meta.result == 'success' && needs.release.result == 'success' "
        "&& needs.meta.outputs.publish == 'true' && needs.meta.outputs.prerelease == 'false'"
    )
    for job_name, token_name, sums_name in (
        ("homebrew-tap", "secrets.HOMEBREW_TAP_TOKEN", "HOMEBREW_SUMS.txt"),
        ("scoop-bucket", "secrets.SCOOP_BUCKET_TOKEN", "SCOOP_SUMS.txt"),
    ):
        pkg_job = jobs[job_name]
        if (pkg_job.get("if") or "").strip() != expected_tap_if:
            raise AssertionError(f"unexpected {job_name} job condition: {pkg_job.get('if')!r}")
        pkg_blob = json.dumps(pkg_job)
        pkg_runs = "\n".join(
            s.get("run", "") for s in pkg_job.get("steps", []) if isinstance(s, dict)
        )
        if token_name not in pkg_blob:
            raise AssertionError(f"{job_name} job missing safety token: {token_name!r}")
        for tok in (
            "--verify-no-downgrade",
            "--downgrade-exit-code 10",
            '[[ "$gen_rc" -eq 10 ]]',
            f"sha256sum --check --strict {sums_name}",
        ):
            if tok not in pkg_runs:
                raise AssertionError(f"{job_name} job missing safety token: {tok!r}")
        if '[[ "$gen_rc" -eq 2 ]]' in pkg_runs:
            raise AssertionError(f"{job_name} must not treat exit code 2 (argparse usage error) as a downgrade skip")
        if "--ignore-missing" in pkg_runs:
            raise AssertionError(f"{job_name} must not use sha256sum --ignore-missing")
        src_steps = [
            s for s in pkg_job.get("steps", [])
            if isinstance(s, dict) and s.get("name") == "Checkout velvet source"
        ]
        if len(src_steps) != 1 or (src_steps[0].get("with") or {}).get("ref") != "${{ github.sha }}":
            raise AssertionError(
                f"{job_name} 'Checkout velvet source' must use ref: '${{{{ github.sha }}}}' "
                "so manual re-publication of older tags runs the active workflow's helper script"
            )

    if re.search(r"git\s+push\b[^\n]*(?:\s-f\b|--force|\s\+\S)", release):
        raise AssertionError("release.yml must never force-push to package manager repos")
    if re.search(r"https://[^\s\"'/]*@", release):
        raise AssertionError("release.yml must never embed credentials/tokens in HTTPS URLs")

    # Release and Docker publish jobs must gate on verification and isolated signing jobs.
    # `always()` runs a job even when a dependency failed, so `needs:` alone does not gate it.
    for job_name, req_needs in (
        ("release", ("verify", "verify-macos", "brain", "brain-macos", "sign-macos", "sign-windows", "apk")),
        ("docker-publish", ("verify", "verify-macos", "brain", "brain-macos")),
        ("sign-macos", ("verify-macos", "brain-macos")),
    ):
        job_needs = jobs[job_name].get("needs", [])
        conditions = _required_conditions(jobs[job_name])
        for req_need in req_needs:
            if req_need not in job_needs:
                raise AssertionError(f"{job_name} job missing required dependency {req_need!r}")
            predicate = f"needs.{req_need}.result == 'success'"
            if predicate not in conditions:
                raise AssertionError(f"{job_name} job `if:` must require {predicate!r}")
    docker_pub_blob = json.dumps(jobs["docker-publish"])
    for tok in ("alias-policy", "promote_latest", "promote_minor"):
        if tok not in docker_pub_blob:
            raise AssertionError(f"docker-publish job missing non-downgrade alias guard token {tok!r}")

    # Release asset parity across release.yml, installers, updater, and packaging/generate-manifests.py.
    expected_brain_assets = {
        "velvet-brain-x86_64-unknown-linux-gnu.tar.gz",
        "velvet-brain-aarch64-unknown-linux-gnu.tar.gz",
        "velvet-brain-aarch64-apple-darwin.tar.gz",
        "velvet-brain-x86_64-apple-darwin.tar.gz",
        "velvet-brain-x86_64-pc-windows-msvc.zip",
    }
    files_block = re.search(r"files:\s*\|\n((?:\s+dist/[^\n]+\n)+)", release)
    assert files_block, "files: block not found in release.yml"
    published_assets = {
        line.strip().removeprefix("dist/")
        for line in files_block.group(1).splitlines()
        if line.strip()
    }
    missing_pub = expected_brain_assets - published_assets
    if missing_pub:
        raise AssertionError(f"release.yml files: missing expected brain assets: {sorted(missing_pub)}")
    for target in (
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
    ):
        if target not in install_sh or target not in update_rs:
            raise AssertionError(f"Unix target {target!r} missing from install-sh.ts or update.rs")
    if "x86_64-pc-windows-msvc" not in install_ps1 or "x86_64-pc-windows-msvc" not in update_rs:
        raise AssertionError("Windows target x86_64-pc-windows-msvc missing from install-ps1.ts or update.rs")

    # Dry-run packaging/generate-manifests.py against synthetic SHA256SUMS.txt and verify outputs.
    with tempfile.TemporaryDirectory() as tmp:
        root_tmp = pathlib.Path(tmp)
        sums_file = root_tmp / "SHA256SUMS.txt"
        digests = {a: hashlib.sha256(a.encode("utf-8")).hexdigest() for a in sorted(published_assets) if a != "SHA256SUMS.txt"}
        sums_file.write_text("".join(f"{h}  {a}\n" for a, h in digests.items()), encoding="utf-8")
        out_dir = root_tmp / "out"
        try:
            subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(ROOT / "packaging/generate-manifests.py"),
                    "--tag",
                    "v0.0.0-contract.1",
                    "--checksums",
                    str(sums_file),
                    "--out",
                    str(out_dir),
                    "--release-date",
                    "2026-12-04",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
        except subprocess.CalledProcessError as exc:
            raise AssertionError(f"packaging/generate-manifests.py failed: {exc.stderr}") from exc

        formula = (out_dir / "homebrew/Formula/velvet.rb").read_text(encoding="utf-8")
        scoop = json.loads((out_dir / "scoop/bucket/velvet.json").read_text(encoding="utf-8"))
        wg_inst = (out_dir / "winget/manifests/g/getvelvet/Velvet/0.0.0-contract.1/getvelvet.Velvet.installer.yaml").read_text(encoding="utf-8")

        for url in re.findall(r"https://github\.com/getvelvet/velvet/releases/download/v0\.0\.0-contract\.1/([^\s\"']+)", formula + "\n" + json.dumps(scoop) + "\n" + wg_inst):
            if url not in published_assets:
                raise AssertionError(f"packaging/generate-manifests.py emitted unpublished asset URL: {url!r}")
        for unix_asset in (
            "velvet-brain-aarch64-apple-darwin.tar.gz",
            "velvet-brain-x86_64-apple-darwin.tar.gz",
            "velvet-brain-aarch64-unknown-linux-gnu.tar.gz",
            "velvet-brain-x86_64-unknown-linux-gnu.tar.gz",
        ):
            if digests[unix_asset] not in formula:
                raise AssertionError(f"Homebrew formula missing expected digest for {unix_asset}")
        win_sha = digests["velvet-brain-x86_64-pc-windows-msvc.zip"]
        if scoop["architecture"]["64bit"]["hash"] != win_sha:
            raise AssertionError("Scoop manifest SHA-256 mismatch")
        if win_sha.upper() not in wg_inst:
            raise AssertionError("WinGet installer manifest missing uppercase SHA-256")
    print(f"  [ok] Linux glibc {glibc_floor} floor, canonical tag regex parity, Homebrew/Scoop tap guards, and packaging manifest parity verified")


def check_focus_lamp_parity() -> None:
    """Lock focus rings and linear progress filaments across every surface to Quiet Champagne (#E9DABB)."""
    theme_zig = (ROOT / "client-tv/engine/src/ui/theme.zig").read_text(encoding="utf-8")
    shaders_zig = (ROOT / "client-tv/engine/src/render/shaders.zig").read_text(encoding="utf-8").split('\ntest "', 1)[0]
    shell_css = (ROOT / "client-tv/web-shell/styles.css").read_text(encoding="utf-8").lower()
    remote_css = (ROOT / "web-remote/styles.css").read_text(encoding="utf-8").lower()
    site_css = (ROOT / "site/public/assets/site.css").read_text(encoding="utf-8").lower()
    android_colors = (ROOT / "client-tv/android/app/src/main/res/values/colors.xml").read_text(encoding="utf-8").lower()
    android_styles = (ROOT / "client-tv/android/app/src/main/res/values/styles.xml").read_text(encoding="utf-8").lower()
    fallback_kt = (ROOT / "client-tv/android/app/src/main/java/tv/getvelvet/VelvetFallbackView.kt").read_text(encoding="utf-8").lower()

    checks = [
        ("theme.zig COLOR_LAMP", "COLOR_LAMP = rgba(233, 218, 187, 255)" in theme_zig),
        ("theme.zig COLOR_FOCUS_RING", "COLOR_FOCUS_RING = COLOR_LAMP" in theme_zig),
        ("theme.zig N_FOCUS_RING", "N_FOCUS_RING = N_LAMP" in theme_zig),
        ("shaders.zig LAMP constant", "const vec3 LAMP = vec3(233.0, 218.0, 187.0) / 255.0;" in shaders_zig),
        ("shaders.zig LAMP focus ring", "CANVAS * ka + LAMP * ra" in shaders_zig and "INK * ra" not in shaders_zig),
        ("shaders.zig LAMP progress pill", "mix(track, LAMP, filled)" in shaders_zig),
        ("web-shell/styles.css --lamp", "--lamp: #e9dabb;" in shell_css and "--focus-ring: var(--lamp);" in shell_css),
        ("web-remote/styles.css --lamp", "--lamp: #e9dabb;" in remote_css and "--focus-ring: var(--lamp);" in remote_css),
        ("site.css --lamp & --focus", "--lamp: #e9dabb;" in site_css and "--focus: #e9dabb;" in site_css),
        ("site.css hero poster ring", "0 0 0 4px var(--lamp)" in site_css),
        ("android colors.xml velvet_lamp", '<color name="velvet_lamp">#e9dabb</color>' in android_colors),
        ("android styles.xml colorAccent", "@color/velvet_lamp" in android_styles),
        ("VelvetFallbackView.kt LAMP scrub", 'color.parsecolor("#e9dabb")' in fallback_kt and "bar(canvas, progress, lamp)" in fallback_kt),
    ]
    failed = [name for name, ok in checks if not ok]
    if failed:
        raise AssertionError(f"Quiet Champagne (#E9DABB) focus/lamp drift detected: {', '.join(failed)}")
    print("  [ok] Focus & lamp parity: Quiet Champagne (#E9DABB) locked across Zig TV, webOS, Web Remote, Site, and Android")


# Samsung's remote: registered key name -> the code it sends.
TIZEN_KEY_CODES = {
    "MediaPlayPause": 10252, "MediaPlay": 415, "MediaPause": 19, "MediaStop": 413,
    "MediaRewind": 412, "MediaFastForward": 417, "MediaTrackPrevious": 10232, "MediaTrackNext": 10233, "Info": 457,
} | {str(digit): 48 + digit for digit in range(10)}


def check_web_tv_platforms() -> None:
    """LG and Samsung share one shell: what it asks of a platform, both must answer."""
    app_js = (ROOT / "client-tv/web-shell/js/app.js").read_text(encoding="utf-8")
    abi_zig = (ROOT / "client-tv/engine/src/web/abi.zig").read_text(encoding="utf-8")
    scripts = {name: (ROOT / f"client-tv/{name}/js/platform.js").read_text(encoding="utf-8") for name in ("webos", "tizen")}
    used = set(re.findall(r"\bPlatform\.(\w+)", app_js))
    for name, source in scripts.items():
        exported = re.search(r"var exported = \{(.*?)\n  \};", source, re.S)
        members = set(re.findall(r"^    (\w+):", exported.group(1), re.M)) if exported else set()
        if missing := used - members:
            raise AssertionError(f"client-tv/{name}/js/platform.js lacks {sorted(missing)}, which web-shell/js/app.js uses")
        flag = extract_one(source, r"coreFlag: (\d+)", f"{name} coreFlag")
        if f"if ((flags & {flag}) != 0) self.state.web_platform = .{name};" not in abi_zig:
            raise AssertionError(f"{name} core flag {flag} does not match client-tv/engine/src/web/abi.zig")

    tizen = scripts["tizen"]
    keys = re.search(r"var KEYS = \[(.*?)\];", tizen, re.S)
    key_map = {int(a): int(b) for a, b in re.findall(r"^    (\d+): (\d+)", tizen, re.M)}
    names = re.findall(r'"(\w+)"', keys.group(1)) if keys else []
    if set(names) != set(TIZEN_KEY_CODES):
        raise AssertionError(f"Tizen registers {sorted(set(names) ^ set(TIZEN_KEY_CODES))} differently than the shell handles")
    for key in names:
        code = key_map.get(TIZEN_KEY_CODES[key], TIZEN_KEY_CODES[key])
        if not (48 <= code <= 57 or f"kc === {code}" in app_js):
            raise AssertionError(f"Tizen claims {key} from the TV, but web-shell/js/app.js ignores key code {code}")
    if key_map.get(10009) != 461:
        raise AssertionError("Samsung's Back (10009) must reach the shell as 461")

    ns = {"w": "http://www.w3.org/ns/widgets", "t": "http://tizen.org/ns/widgets"}
    widget = ET.parse(ROOT / "client-tv/tizen/config.xml").getroot()
    app = widget.find("t:application", ns)
    setting = widget.find("t:setting", ns)
    access = widget.find("w:access", ns)
    checks = {
        # An installed app updates only under the same ID.
        "app id": app.get("id") == "getvelvet0.Velvet" and app.get("package") == "getvelvet0",
        "required_version": app.get("required_version") == "5.5",
        "TV profile": widget.find("t:profile", ns).get("name") == "tv-samsung",
        "hwkey-event (Back reaches the page)": setting.get("hwkey-event") == "enable",
        "access origin (the Brain's address is the user's own)": access.get("origin") == "*" and access.get("subdomains") == "true",
    }
    if failed := [name for name, ok in checks.items() if not ok]:
        raise AssertionError(f"Tizen config.xml: {', '.join(failed)}")
    privileges = {p.get("name") for p in widget.findall("t:privilege", ns)}
    needed = {"http://tizen.org/privilege/internet"}
    for api, privilege in {
        "tvinputdevice.": "http://tizen.org/privilege/tv.inputdevice",
        "w.productinfo.": "http://developer.samsung.com/privilege/productinfo",
        "w.network.": "http://developer.samsung.com/privilege/network.public",
    }.items():
        if api in tizen:
            needed.add(privilege)
    if privileges != needed:
        raise AssertionError(f"Tizen config.xml privileges differ from the APIs platform.js calls: {sorted(privileges ^ needed)}")
    print("  [ok] Web TV platforms: contract members, core flags, remote keys, and Tizen config.xml agree")


def check_claude_denies() -> None:
    # `.claude/settings.json` Read() denies are a case-sensitive agent guardrail that
    # complements, not replaces, the case-insensitive tracked-file gate in
    # scripts/check-hygiene.sh. Both share the hygiene basename globs printed below.
    globs = subprocess.check_output(
        ["bash", "scripts/check-hygiene.sh", "--print-globs"], cwd=ROOT, text=True,
    ).splitlines()
    settings = json.loads((ROOT / ".claude/settings.json").read_text(encoding="utf-8"))
    required = {f"Read({prefix}**/{glob})" for prefix in ("//", "") for glob in globs}
    missing = required.difference(settings["permissions"]["deny"])
    if not required or missing:
        raise AssertionError(f"Sync .claude/settings.json with hygiene globs. Missing {sorted(missing)}")
    print("  [ok] Claude denies cover repository hygiene globs")


# ---------------------------------------------------------------------------
# HTTP API reference parity (docs/openapi.yaml + docs/API.md vs the axum router)
# ---------------------------------------------------------------------------

BRAIN_SRC = ROOT / "crates/velvet-brain/src"
HTTP_METHODS = ("get", "post", "put", "patch", "delete", "head", "options", "trace")
WILDCARD_PATH = "x-velvet-wildcard-path"
# Comments and literals, so bracket matching never trips over their contents.
RUST_OPAQUE = re.compile(
    r"//[^\n]*|/\*.*?\*/"
    r"|\bb?r(?P<hashes>#*)\".*?\"(?P=hashes)"
    r"|\bb?\"(?:\\.|[^\"\\])*\"|\"(?:\\.|[^\"\\])*\""
    r"|'(?:\\u\{[^}]*\}|\\x[0-9A-Fa-f]{2}|\\.|[^'\\])'",
    re.S,
)


@functools.lru_cache(maxsize=None)
def _rust_source(path: pathlib.Path) -> tuple[str, str]:
    """(source, same-length copy with comments and literal contents blanked)."""
    text = path.read_text(encoding="utf-8")

    def blank(m: re.Match[str]) -> str:
        s = m.group(0)
        if s.startswith(("//", "/*")):
            return re.sub(r"[^\n]", " ", s)
        return '"' + re.sub(r"[^\n]", " ", s[1:-1]) + '"'

    return text, RUST_OPAQUE.sub(blank, text)


def _closing(masked: str, open_at: int) -> int:
    """Index of the bracket that closes the one at `open_at`."""
    depth = 0
    for i in range(open_at, len(masked)):
        if masked[i] in "([{":
            depth += 1
        elif masked[i] in ")]}":
            depth -= 1
            if depth == 0:
                return i
    raise AssertionError("unbalanced brackets in Rust source")


def _call_args(masked: str, open_at: int) -> list[tuple[int, int]]:
    """Spans of the top-level arguments of the call whose `(` is at `open_at`."""
    end = _closing(masked, open_at)
    spans, start, i = [], open_at + 1, open_at + 1
    while i < end:
        if masked[i] in "([{":
            i = _closing(masked, i)
        elif masked[i] == ",":
            spans.append((start, i))
            start = i + 1
        i += 1
    if masked[start:end].strip():
        spans.append((start, end))
    return spans


def _rust_child_module(path: pathlib.Path, name: str) -> pathlib.Path | None:
    base = path.parent if path.name in ("lib.rs", "mod.rs") else path.with_suffix("")
    return next((p for p in (base / f"{name}.rs", base / name / "mod.rs") if p.is_file()), None)


def _rust_parent_module(path: pathlib.Path) -> pathlib.Path:
    folder = path.parent.parent if path.name == "mod.rs" else path.parent
    if folder == BRAIN_SRC:
        return BRAIN_SRC / "lib.rs"
    return next(p for p in (folder.with_suffix(".rs"), folder / "mod.rs") if p.is_file())


def _find_rust_fn(path: pathlib.Path, dotted: str) -> tuple[pathlib.Path, int, int]:
    """Resolve `a::b::name` seen in `path` to (file, body start, body end), following re-exports."""
    *modules, name = dotted.split("::")
    where = path
    for segment in modules:
        if segment == "crate":
            where = BRAIN_SRC / "lib.rs"
        elif segment == "super":
            where = _rust_parent_module(where)
        elif segment != "self":
            child = _rust_child_module(where, segment)
            if child is None:
                raise AssertionError(f"{path.relative_to(ROOT)}: cannot resolve module {segment!r} in {dotted}()")
            where = child
    _, masked = _rust_source(where)
    found = list(re.finditer(rf"^[ \t]*(?:pub(?:\([^)]*\))?\s+)?fn\s+{name}\b", masked, re.M))
    if len(found) == 1:
        params = masked.index("(", found[0].end())
        body = masked.index("{", _closing(masked, params))
        return where, body + 1, _closing(masked, body)
    if not found:
        for use in re.finditer(r"\buse\s+([\w:]+?)::(?:\{([^}]*)\}|(\w+))\s*;", masked):
            names = re.split(r"[\s,]+", use.group(2) or use.group(3))
            if name in names:
                return _find_rust_fn(where, f"{use.group(1)}::{name}")
    raise AssertionError(f"{where.relative_to(ROOT)}: expected one definition of fn {name}, found {len(found)}")


@functools.lru_cache(maxsize=None)
def _router_fns() -> frozenset[str]:
    """Names of the crate's functions that return an axum `Router`, such as `routes`."""
    names = set()
    for path in BRAIN_SRC.rglob("*.rs"):
        if "Router" not in path.read_text(encoding="utf-8"):
            continue
        _, masked = _rust_source(path)
        for fn in re.finditer(r"\bfn\s+(\w+)", masked):
            after_params = _closing(masked, masked.index("(", fn.end())) + 1
            returns = re.compile(r"\s*->[^{;]*").match(masked, after_params)
            if returns and re.search(r"\bRouter\b", returns.group()):
                names.add(fn.group(1))
    return frozenset(names)


def _route_methods(path: pathlib.Path, start: int, end: int) -> set[str]:
    """HTTP methods of an axum `MethodRouter` expression such as `get(a).post(b).layer(c)`."""
    _, masked = _rust_source(path)
    expr = masked[start:end]
    methods: set[str] = set()
    at = 0
    while expr[at:].strip():
        call = re.compile(r"\s*(\.?)\s*([\w:]+)\s*\(").match(expr, at)
        if call is None:
            raise AssertionError(f"{path.relative_to(ROOT)}: unsupported route handler expression {expr.strip()!r}")
        chained, target = call.groups()
        name = target.rsplit("::", 1)[-1]
        if name in HTTP_METHODS and target in (name, f"routing::{name}", f"axum::routing::{name}"):
            methods.add(name.upper())
        elif not chained:
            methods |= _route_methods(*_find_rust_fn(path, target))
        elif name not in ("layer", "route_layer"):
            raise AssertionError(f"{path.relative_to(ROOT)}: unsupported route builder .{name}() in {expr.strip()!r}")
        at = _closing(expr, call.end() - 1) + 1
    if not methods:
        raise AssertionError(f"{path.relative_to(ROOT)}: no HTTP method in {expr.strip()!r}")
    return methods


# Router builders that never add a path of their own.
ROUTER_PASSTHROUGH = ("layer", "route_layer", "with_state", "fallback", "method_not_allowed_fallback")


def _nested_path(prefix: str, route: str) -> str:
    """Path of `route` inside `.nest(prefix, ...)`, joined the way axum joins it."""
    if prefix.endswith("/"):
        return prefix + route.lstrip("/")
    return prefix if prefix and route == "/" else prefix + route


def mounted_routes(path: pathlib.Path, fn: str) -> set[tuple[str, str]]:
    """Every (METHOD, path) mounted by the router that `fn` returns.

    Evaluates the returned expression instead of collecting `.route()` calls, so a router that is built but
    never merged doesn't count. Anything this reader does not understand raises, so no route can hide behind
    a new axum idiom. Paths keep axum's spelling, including `{*wildcard}`.
    """
    where, start, end = _find_rust_fn(path, fn)
    text, masked = _rust_source(where)
    label = f"{where.relative_to(ROOT)}: {fn}()"
    if re.search(r"\breturn\b", masked[start:end]):
        raise AssertionError(f"{label} uses `return`, so its routes can't be read from its last expression")

    # Split the body into its top-level statements. What follows the last `;` is the returned router.
    statements: list[tuple[int, int]] = []
    at = begin = start
    while at < end:
        if masked[at] in "([{":
            at = _closing(masked, at)
        elif masked[at] == ";":
            statements.append((begin, at))
            begin = at + 1
        at += 1
    bindings: dict[str, list[tuple[int, int]]] = {}
    for lo, hi in statements:
        if let := re.compile(r"\s*let\s+(?:mut\s+)?(\w+)\s*(?::[^=]*)?=").match(masked, lo, hi):
            bindings.setdefault(let.group(1), []).append((let.end(), hi))
    merged: set[str] = set()

    def literal(span: tuple[int, int]) -> str:
        raw = text[span[0]:span[1]].strip()
        if not re.fullmatch(r'"[^"\\]*"', raw):
            raise AssertionError(f"{label}: route path must be a plain string literal, found {raw!r}")
        return raw[1:-1]

    def args(name: str, open_at: int, count: int) -> list[tuple[int, int]]:
        spans = _call_args(masked, open_at)
        if len(spans) != count:
            raise AssertionError(f"{label}: .{name}() takes {count} arguments, found {len(spans)}")
        return spans

    def router(lo: int, hi: int) -> set[tuple[str, str]]:
        """Routes of the router expression in `lo..hi`: a known head, then a chain of builder calls."""
        shown = " ".join(text[lo:hi].split())[:80]
        head = re.compile(r"\s*([A-Za-z_]\w*(?:::\w+)*)\s*(\(?)").match(masked, lo, hi)
        if head is None:
            raise AssertionError(f"{label}: unsupported router expression {shown!r}")
        target, call = head.groups()
        if call:
            close = _closing(masked, head.end() - 1)
            passed = _call_args(masked, head.end() - 1)
            at = close + 1
            if target in ("Router::new", "axum::Router::new") and not passed:
                routes: set[tuple[str, str]] = set()
            # State may be handed to a router function. A router may not: the function could change or drop it.
            elif all(re.fullmatch(r"&?state(?:\.clone\(\))?", masked[a:b].strip()) for a, b in passed):
                routes = mounted_routes(where, target)
            else:
                raise AssertionError(f"{label}: unsupported router wrapper {shown!r}")
        else:
            at = head.end()
            # Exactly one plain `let` and this one use: reassigning or shadowing it would add a third mention.
            mentions = re.findall(rf"(?<![\w.:]){target}\b(?!\s*::)", masked[start:end])
            if len(bindings.get(target, [])) != 1 or len(mentions) != 2:
                raise AssertionError(f"{label}: router `{target}` must be one `let` that is used once")
            merged.add(target)
            routes = router(*bindings[target][0])

        builder = re.compile(r"\s*\.\s*(\w+)\s*\(")
        while masked[at:hi].strip():
            step = builder.match(masked, at, hi)
            if step is None:
                rest = " ".join(text[at:hi].split())[:80]
                raise AssertionError(f"{label}: unsupported router expression {rest!r}")
            name, open_at = step.group(1), step.end() - 1
            if name == "route":
                path_arg, handler = args(name, open_at, 2)
                routes |= {(method, literal(path_arg)) for method in _route_methods(where, *handler)}
            elif name == "merge":
                routes |= router(*args(name, open_at, 1)[0])
            elif name == "nest":
                prefix_arg, inner = args(name, open_at, 2)
                prefix = literal(prefix_arg)
                routes |= {(method, _nested_path(prefix, route)) for method, route in router(*inner)}
            elif name not in ROUTER_PASSTHROUGH:
                raise AssertionError(f"{label}: .{name}() is not covered by the API contract check")
            at = _closing(masked, open_at) + 1
        return routes

    routes = router(begin, end)
    # By name, not by resolved path: a false match fails loudly, a missed router would not.
    builds_router = re.compile(rf"\bRouter\b|\b(?:{'|'.join(sorted(_router_fns()))})\s*\(")
    for name, spans in bindings.items():
        if name not in merged and any(builds_router.search(masked, lo, hi) for lo, hi in spans):
            raise AssertionError(f"{label}: router `{name}` is built but never merged into the returned router")
    return routes


def _load_openapi(path: pathlib.Path) -> dict:
    import yaml  # type: ignore[import-not-found]

    class Loader(getattr(yaml, "CSafeLoader", yaml.SafeLoader)):
        """PyYAML keeps the last of two equal keys; here a repeated path must not vanish silently."""

        def construct_mapping(self, node, deep=False):
            seen = set()
            for key, _ in node.value:
                if key.value in seen:
                    raise AssertionError(f"{path.name}:{key.start_mark.line + 1}: duplicate key {key.value!r}")
                seen.add(key.value)
            return super().construct_mapping(node, deep=deep)

    return yaml.load(path.read_text(encoding="utf-8"), Loader=Loader)  # noqa: S506 (SafeLoader subclass)


def _openapi_target(spec: dict, ref: str) -> object:
    """The node a local `#/...` reference points at; raises when it does not exist."""
    node: object = spec
    if not ref.startswith("#/"):
        raise AssertionError(f"docs/openapi.yaml: only local references are supported, found {ref!r}")
    for part in ref[2:].split("/"):
        part = part.replace("~1", "/").replace("~0", "~")
        if not isinstance(node, dict) or part not in node:
            raise AssertionError(f"docs/openapi.yaml: unresolved $ref {ref!r}")
        node = node[part]
    return node


def _check_openapi_refs(spec: dict) -> int:
    count = 0
    stack: list[object] = [spec]
    while stack:
        node = stack.pop()
        if isinstance(node, list):
            stack.extend(node)
        elif isinstance(node, dict):
            refs = [node["$ref"]] if isinstance(node.get("$ref"), str) else []
            if isinstance(node.get("discriminator"), dict):
                refs += node["discriminator"].get("mapping", {}).values()
            for ref in refs:
                _openapi_target(spec, ref)
            count += len(refs)
            stack.extend(node.values())
    return count


def _openapi_routes(spec: dict) -> set[tuple[str, str]]:
    """Documented (METHOD, path) pairs in axum's spelling.

    OpenAPI templates can't say that a parameter spans several segments, so a path parameter that stands for
    axum's `{*name}` carries `x-velvet-wildcard-path: true`.
    """
    routes: set[tuple[str, str]] = set()
    operation_ids: set[str] = set()
    for path, item in spec["paths"].items():
        for method in HTTP_METHODS:
            if method not in item:
                continue
            operation = item[method]
            if operation["operationId"] in operation_ids:
                raise AssertionError(f"docs/openapi.yaml: duplicate operationId {operation['operationId']!r}")
            operation_ids.add(operation["operationId"])
            params = [
                _openapi_target(spec, p["$ref"]) if "$ref" in p else p
                for p in item.get("parameters", []) + operation.get("parameters", [])
            ]
            declared = {p["name"] for p in params if p["in"] == "path"}
            wanted = set(re.findall(r"\{(\w+)\}", path))
            if declared != wanted:
                raise AssertionError(
                    f"docs/openapi.yaml: {method.upper()} {path} declares path parameters "
                    f"{sorted(declared)}, expected {sorted(wanted)}"
                )
            wildcards = {p["name"] for p in params if WILDCARD_PATH in p}
            if any(p[WILDCARD_PATH] is not True or p["in"] != "path" for p in params if WILDCARD_PATH in p):
                raise AssertionError(
                    f"docs/openapi.yaml: {method.upper()} {path}: {WILDCARD_PATH} must be `true` on a path parameter"
                )
            axum_path = re.sub(r"\{(\w+)\}", lambda m: f"{{*{m[1]}}}" if m[1] in wildcards else m[0], path)
            routes.add((method.upper(), axum_path))
    return routes


def _api_doc_routes(markdown: str) -> set[tuple[str, str]]:
    """Endpoints documented by a heading such as ``### `GET /health` ``."""
    methods = "|".join(HTTP_METHODS).upper()
    return {
        route
        for heading in re.findall(r"^#{2,6} .*$", markdown, re.M)
        for route in re.findall(rf"`({methods}) (/[^`\s]*)`", heading)
    }


def check_http_api_reference(
    openapi: pathlib.Path = ROOT / "docs/openapi.yaml", api_doc: pathlib.Path = ROOT / "docs/API.md"
) -> None:
    mounted = mounted_routes(BRAIN_SRC / "http.rs", "create_router")
    spec = _load_openapi(openapi)
    if spec.get("openapi") != "3.1.0":
        raise AssertionError(f"docs/openapi.yaml: expected openapi 3.1.0, found {spec.get('openapi')!r}")
    refs = _check_openapi_refs(spec)
    problems = []
    for doc, documented in (
        ("docs/openapi.yaml", _openapi_routes(spec)),
        ("docs/API.md", _api_doc_routes(api_doc.read_text(encoding="utf-8"))),
    ):
        for title, drift in (
            ("missing (mounted by velvet-brain, not documented)", mounted - documented),
            ("extra (documented, not mounted by velvet-brain)", documented - mounted),
        ):
            if drift:
                lines = "".join(f"\n    {m} {p}" for m, p in sorted(drift, key=lambda r: (r[1], r[0])))
                problems.append(f"\n  {doc} {title}:{lines}")
    if problems:
        raise AssertionError(
            "HTTP API reference drift. Update docs/openapi.yaml and docs/API.md together with the router."
            + "".join(problems)
        )
    print(
        f"  [ok] HTTP API reference: {len(mounted)} routes on {len({p for _, p in mounted})} paths match "
        f"docs/openapi.yaml ({refs} refs resolve) and docs/API.md"
    )


# ---------------------------------------------------------------------------
# Windowless subprocesses (velvet-brain/src/process.rs is the only raw spawner)
# ---------------------------------------------------------------------------

# Raw spawns that deliberately act on the caller's own terminal: (file, program expression).
INTERACTIVE_SPAWNS = {
    # Unix-only: `stty` toggles echo on the inherited TTY while a CLI secret is typed.
    ("crates/velvet-brain/src/cli/stdin_secret.rs", '"stty"'),
}
RUST_TEST_ATTR = re.compile(r"#\[\s*(?:cfg\s*(?P<cfg>(?=\())|(?:tokio\s*::\s*)?test\s*(?=[\](]))")
RAW_SPAWN = re.compile(r"\bprocess\s*::\s*Command\s*::\s*new\s*(?=\()")
# Imports and aliases would let a raw `Command::new` hide from RAW_SPAWN.
COMMAND_IMPORT = re.compile(
    r"\buse\b[^;]*?\bprocess\s*(?:::\s*(?:Command\b|\*|\{[^;]*?(?:\bCommand\b|\*|\bself\s+as\b))|as\b)[^;]*;"
    r"|\btype\s+\w+\s*=[^;]*\bprocess\s*::\s*Command\s*;"
)


def _rust_item_end(masked: str, at: int) -> int:
    """End of the item or statement at `at`, including any further attributes on it."""
    while attr := re.compile(r"\s*#(?=\[)").match(masked, at):
        at = _closing(masked, attr.end()) + 1
    while at < len(masked):
        if masked[at] in "([":
            at = _closing(masked, at)
        elif masked[at] == "{":
            return _closing(masked, at) + 1
        elif masked[at] in ";,)]}":
            return at
        at += 1
    return at


def _cfg_needs_test(predicate: str) -> bool:
    """Whether a cfg predicate holds only in test builds: `test`, or an `all(...)` with such an operand."""
    predicate = predicate.strip()
    if not (every := re.match(r"all\s*(?=\()", predicate)):
        return predicate == "test"
    return any(_cfg_needs_test(predicate[a:b]) for a, b in _call_args(predicate, every.end()))


def _production_rust(src: pathlib.Path) -> dict[pathlib.Path, str]:
    """Masked source of every file under `src`, without test-only items and test module files."""
    sources: dict[pathlib.Path, str] = {}
    test_files: set[pathlib.Path] = set()
    for path in sorted(src.rglob("*.rs")):
        masked = _rust_source(path)[1]
        at = 0
        while attr := RUST_TEST_ATTR.search(masked, at):
            at = attr.end()
            if attr["cfg"] is not None and not _cfg_needs_test(masked[at + 1:_closing(masked, at)]):
                continue
            end = _rust_item_end(masked, attr.start())
            item = masked[attr.start():end]
            if module := re.search(r"\bmod\s+(\w+)\s*$", item):
                if child := _rust_child_module(path, module[1]):
                    test_files.add(child)
            masked = masked[:attr.start()] + re.sub(r"[^\n]", " ", item) + masked[end:]
        sources[path] = masked
    test_dirs = {p.parent if p.name == "mod.rs" else p.with_suffix("") for p in test_files}
    return {
        path: masked for path, masked in sources.items()
        if path not in test_files and test_dirs.isdisjoint(path.parents)
    }


def check_windowless_subprocesses() -> None:
    helpers = BRAIN_SRC / "process.rs"
    problems, interactive, scanned = [], set(), 0
    for src in sorted(ROOT.glob("crates/*/src")):
        for path, masked in _production_rust(src).items():
            scanned += 1
            text = _rust_source(path)[0]
            name = path.relative_to(ROOT).as_posix()

            def report(at: int, what: str) -> None:
                problems.append(f"\n    {name}:{masked.count(chr(10), 0, at) + 1}: {what}")

            if path == helpers:
                for fn in ("tokio_command", "std_command"):
                    _, start, end = _find_rust_fn(path, fn)
                    if not re.search(
                        r"#\[cfg\(windows\)\]\s*\{[^}]*\bcommand\.creation_flags\(CREATE_NO_WINDOW\);\s*\}\s*command\s*$",
                        masked[start:end],
                    ):
                        report(start, f"{fn}() must apply CREATE_NO_WINDOW on Windows")
                continue
            for spawn in RAW_SPAWN.finditer(masked):
                args = _call_args(masked, spawn.end())
                key = (name, text[args[0][0]:args[0][1]].strip() if args else "")
                if key in INTERACTIVE_SPAWNS:
                    interactive.add(key)
                else:
                    report(spawn.start(), f"raw Command::new({key[1]})")
            for use in COMMAND_IMPORT.finditer(masked):
                report(use.start(), "imports or aliases process::Command; write the full path so spawns stay visible")
            # `creation_flags` replaces the helper's flags instead of adding to them, and Windows
            # ignores CREATE_NO_WINDOW when CREATE_NEW_CONSOLE is also set.
            for flags in re.finditer(r"\bcreation_flags\s*(?=\()", masked):
                value = masked[flags.end():_closing(masked, flags.end())]
                if "CREATE_NO_WINDOW" not in value:
                    report(flags.start(), "creation_flags() drops CREATE_NO_WINDOW")
                elif "CREATE_NEW_CONSOLE" in value:
                    report(flags.start(), "CREATE_NEW_CONSOLE overrides CREATE_NO_WINDOW")
    if problems:
        raise AssertionError(
            "Subprocesses that can flash a console window from velvet-brainw.exe. Use crate::process::tokio_command or "
            "crate::process::std_command (INTERACTIVE_SPAWNS is only for commands that need the caller's terminal):"
            + "".join(problems)
        )
    if stale := INTERACTIVE_SPAWNS - interactive:
        raise AssertionError(f"Remove stale INTERACTIVE_SPAWNS entries: {sorted(stale)}")
    print(f"  [ok] Windowless subprocesses: {scanned} production Rust files spawn through velvet-brain process.rs")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--so", action="append", default=[], help="Built libvelvet_engine.so to verify (JNI exports, NDK imports, pre-29 TLS gate, arm64 16 KiB LOAD alignment)")
    ap.add_argument("--so-only", action="store_true", help="Only run JNI/ELF checks against the supplied --so files (skip static repo/workflow contract checks)")
    args = ap.parse_args()
    if args.so_only:
        if not args.so:
            ap.error("--so-only requires at least one --so path")
        check_jni_parity([pathlib.Path(p) for p in args.so])
        return 0
    check_jni_parity([pathlib.Path(p) for p in args.so])
    check_claude_denies()
    check_focus_lamp_parity()
    check_web_tv_platforms()
    check_enum_parity()
    check_caption_enum_parity()
    check_art_container_parity()
    check_toolchain_pins()
    check_plugin_distribution()
    check_nas_templates()
    check_android_signing_contract()
    check_self_hosted_runner_isolation()
    check_macos_signing_contract()
    check_windows_signing_contract()
    check_linux_abi_and_packaging_contract()
    check_web_font_budgets()
    check_goose_freshness()
    check_packaged_files_exist()
    check_discovery_catalog_parity()
    check_http_api_reference()
    check_windowless_subprocesses()
    subprocess.run([sys.executable, str(ROOT / "scripts/update-third-party-notices.py"), "--check"], check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
