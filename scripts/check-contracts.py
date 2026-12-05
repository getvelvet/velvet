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
  5. Goose ranker source hash vs generated/ranker.goose.sha256.
  6. Discovery catalog parity: velvet-brain series.rs `build_discovery_catalog` vs the TV
     engine's `BUILTIN_CATEGORIES` defaults (ids, labels, groups, sections, order), including
     the Movies Studios / Series Networks shelves.
"""

from __future__ import annotations

import argparse
import hashlib
import pathlib
import re
import subprocess
import sys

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
        r"pub\s+export\s+fn\s+Java_dev_bread_velvet_VelvetNativeBridge_(\w+)\s*\(([^)]*)\)\s*callconv\([^\)]+\)\s*([A-Za-z0-9_.]+)",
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


def check_jni_parity(so_paths: list[pathlib.Path]) -> None:
    kt_path = ROOT / "client-tv/android/app/src/main/java/dev/bread/velvet/VelvetNativeBridge.kt"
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
        res = subprocess.run(["nm", "-D", "--defined-only", str(so)], capture_output=True, text=True, check=True)
        exported = {
            line.split()[-1]
            for line in res.stdout.splitlines()
            if len(line.split()) >= 3
        }
        missing = [
            f"Java_dev_bread_velvet_VelvetNativeBridge_{name}"
            for name in sorted(kt)
            if f"Java_dev_bread_velvet_VelvetNativeBridge_{name}" not in exported
        ]
        if missing:
            raise AssertionError(f"{so} is missing exported JNI symbols: {missing}")
    print(f"  [ok] JNI parity: {len(kt)} exports match VelvetNativeBridge.kt <-> jni.zig" + (f" + {len(so_paths)} .so ELF(s)" if so_paths else ""))


def check_enum_parity() -> None:
    proto_kt = (ROOT / "client-tv/android/app/src/main/java/dev/bread/velvet/VelvetProtocol.kt").read_text(encoding="utf-8")
    nav_kt = (ROOT / "client-tv/android/app/src/main/java/dev/bread/velvet/NavSoundConfig.kt").read_text(encoding="utf-8")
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
    cfg_kt = (ROOT / "client-tv/android/app/src/main/java/dev/bread/velvet/CaptionConfig.kt").read_text(encoding="utf-8")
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
    release_yml = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    ci_yml = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    build_zig = (ROOT / "client-tv/engine/build.zig").read_text(encoding="utf-8")
    gradle = (ROOT / "client-tv/android/app/build.gradle.kts").read_text(encoding="utf-8")
    contributing = (ROOT / ".github/CONTRIBUTING.md").read_text(encoding="utf-8")
    android_readme = (ROOT / "client-tv/android/README.md").read_text(encoding="utf-8")

    def eq(name: str, values: dict[str, str]) -> None:
        uniq = set(values.values())
        if len(uniq) != 1:
            raise AssertionError(f"Toolchain pin drift for {name}: {values}")

    eq("RUST_VERSION", {
        "Dockerfile": extract_one(dockerfile, r"ARG\s+RUST_VERSION=([^\s]+)", "Dockerfile RUST_VERSION"),
        "release.yml env": extract_one(release_yml, r'RUST_VERSION:\s*"([^"]+)"', "release.yml RUST_VERSION"),
        "release.yml containers": extract_one(release_yml, r"container:\s*rust:([0-9.]+)-bookworm", "release.yml container"),
        "ci.yml": extract_one(ci_yml, r'RUST_VERSION:\s*"([^"]+)"', "ci.yml RUST_VERSION"),
    })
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
    for wf_rel, wf_text in [(".github/workflows/ci.yml", ci_yml), (".github/workflows/release.yml", release_yml)]:
        for m in re.finditer(r"^\s*-?\s*uses:\s*([^\s#]+)", wf_text, re.M):
            ref = m.group(1)
            if not re.search(r"@[0-9a-f]{40}$", ref):
                raise AssertionError(f"{wf_rel} has non-40-char SHA pin in uses: {ref!r}")
    print("  [ok] Toolchain pins and 40-char workflow action SHAs agree across Dockerfile, release.yml, ci.yml, build.zig, and build.gradle.kts")


def check_web_font_budgets() -> None:
    budgets = {
        "web-remote/fonts/newsreader-regular.woff2": 48 * 1024,
        "web-remote/fonts/inter-variable.woff2": 64 * 1024,
    }
    for rel, cap in budgets.items():
        p = ROOT / rel
        size = p.stat().st_size
        if size >= cap:
            raise AssertionError(f"{rel} is {size} bytes (budget < {cap} bytes)")
    print("  [ok] Web remote subsetted font budgets within limits")


def check_goose_freshness() -> None:
    src = ROOT / "crates/velvet-ranker/goose/ranker.goose"
    stamp = ROOT / "crates/velvet-ranker/generated/ranker.goose.sha256"
    actual = hashlib.sha256(src.read_bytes()).hexdigest()
    expected = stamp.read_text(encoding="utf-8").strip().split()[0]
    if actual != expected:
        raise AssertionError(
            f"goose/ranker.goose changed ({actual[:12]} != {expected[:12]}); "
            "run crates/velvet-ranker/goose/regenerate.sh to update generated/ranker_goose.c"
        )
    print("  [ok] Goose ranker source hash matches generated/ranker.goose.sha256")


def check_discovery_catalog_parity() -> None:
    series_rs = (ROOT / "crates/velvet-brain/src/series.rs").read_text(encoding="utf-8")
    state_zig = (ROOT / "client-tv/engine/src/core/state.zig").read_text(encoding="utf-8")
    rs_block = re.search(r"fn build_discovery_catalog\(\)[^{]*\{(.*?)DiscoveryCatalog \{ categories", series_rs, re.S)
    assert rs_block, "build_discovery_catalog not found in series.rs"
    zig_block = re.search(r"const BUILTIN_CATEGORIES = \[_\]BuiltinCategory\{(.*?)\n\};", state_zig, re.S)
    assert zig_block, "BUILTIN_CATEGORIES not found in state.zig"
    # Only active rows count: a commented-out row must read as drift, not as a match.
    rs_body = strip_comments(rs_block.group(1))
    zig_body = strip_comments(zig_block.group(1))
    rs_cats = re.findall(r'\bcat\("([^"]+)",\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)"\)', rs_body)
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
    release = (ROOT / ".github/workflows/release.yml").read_text()
    assert set(re.findall(r'^  "([\w-]+):[^"]*:prod:v[12]"$', build, re.M)) == core
    assert set(extract_one(docker, r"SHIPPED_PLUGINS=\(([^)]+)\)", "Docker plugins").split()) == core
    assert set(extract_one(release, r'SHIPPED_PLUGINS: "([^"]+)"', "release plugins").split()) == core

    # A core-only checkout still verifies the delivery contract. A checkout
    # with the staged pack also guards the standalone copies against drift.
    pack = ROOT / "provider-pack"
    if pack.is_dir():
        for source, snapshot in (
            (ROOT / "plugins/build-component.sh", pack / "build-component.sh"),
            *((p, pack / "wit" / p.name) for p in (ROOT / "wit").glob("*.wit")),
            *((p, pack / p.relative_to(ROOT / "plugins"))
              for p in (ROOT / "plugins/common").rglob("*") if p.is_file()),
        ):
            assert source.read_bytes() == snapshot.read_bytes(), f"standalone provider pack snapshot drift: {snapshot}"
    print("  [ok] Core build, Docker, and release ship the same three plugins")


def check_art_container_parity() -> None:
    rs_etc2 = (ROOT / "crates/velvet-artwork/src/etc2.rs").read_text(encoding="utf-8")
    rs_art_lib = (ROOT / "crates/velvet-artwork/src/lib.rs").read_text(encoding="utf-8")
    zig_tex = (ROOT / "client-tv/engine/src/render/textures.zig").read_text(encoding="utf-8")
    kt_etc2 = (ROOT / "client-tv/android/app/src/main/java/dev/bread/velvet/Etc2Art.kt").read_text(encoding="utf-8")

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
    release = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
    required = [
        "secrets.ANDROID_KEYSTORE_BASE64",
        "secrets.ANDROID_KEYSTORE_PASSWORD",
        "secrets.ANDROID_KEY_ALIAS",
        "secrets.ANDROID_KEY_PASSWORD",
        "vars.ANDROID_RELEASE_CERT_SHA256",
        "--ks-pass env:KS_PASS",
        "--key-pass env:KEY_PASS",
        'zipalign" -P 16 -f 4',
        'zipalign" -c -P 16 4',
    ]
    missing = [tok for tok in required if tok not in release]
    if missing:
        raise AssertionError(f".github/workflows/release.yml missing Android signing contract tokens: {missing}")
    print("  [ok] Android release signing contract: secrets, env-based passwords, cert pin, and 16KB zipalign intact")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--so", action="append", default=[], help="Built libvelvet_engine.so to verify with nm -D")
    args = ap.parse_args()
    check_jni_parity([pathlib.Path(p) for p in args.so])
    check_enum_parity()
    check_caption_enum_parity()
    check_art_container_parity()
    check_toolchain_pins()
    check_plugin_distribution()
    check_android_signing_contract()
    check_web_font_budgets()
    check_goose_freshness()
    check_discovery_catalog_parity()
    return 0


if __name__ == "__main__":
    sys.exit(main())
