#!/usr/bin/env python3
"""Repeatable, non-intrusive physical TV hardware verification & telemetry harness.

Verifies live Velvet deployments across:
  - Velvet Brain (HTTP /health, /api/v1/home, live VET2/ETC2 container math,
    /api/v1/streams/resolve, /api/v1/subtitles/search)
  - Android TV / Fire TV devices over ADB (APK/JNI integrity, display/HDR modes,
    audio HAL/policy, MediaCodec XML, meminfo/GL mtrack, VelvetPerf/VelvetState
    logcat telemetry, crash-free audit, optional non-destructive D-pad sweep)
  - LG webOS TVs over SSH + Luna + localhost CDP (installed bundle SHA-256 parity,
    stale-renderer detection, v3 Nap x Oxblood tokens/fonts, Wasm32 SIMD & ABI,
    Brain URL cold-launch persistence, Starfish codecs, renderer RSS, optional
    silent D-pad/Detail/Source-Picker/Settings/pointer rAF + longtask sweep)

Safety defaults:
  - NEVER hardcodes personal IPs, hostnames, MACs, serials, or credentials.
  - Active Playback Guard: automatically locks any Android/Fire TV playing active
    media in another app (e.g., Netflix) to read-only inspection.
  - HDMI-CEC Topology Guard: refuses to wake asleep HDMI dongles unless
    --allow-wake is explicitly passed, avoiding accidental CEC input switches.
  - Sanitized reporting: --sanitize (default on for Markdown) redacts RFC1918/
    CGNAT/Tailscale IPv4 addresses, tokens, and home paths before sharing.
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import json
import os
import re
import shlex
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
STAGE_WEB_TV = REPO_ROOT / "scripts" / "stage-web-tv.py"
WEBOS_APP_ID = "tv.getvelvet"
WEBOS_REMOTE_APP_DIR = f"/media/developer/apps/usr/palm/applications/{WEBOS_APP_ID}"

VET2_MAGIC = b"VET2"
VET2_HEADER_BYTES = 16
VET2_VERSION = 1
VET2_FORMAT_ETC2_RGB8 = 1

VELVET_PERF_RE = re.compile(
    r"fps=(?P<fps>[0-9.]+)\s+frame_ms=(?P<p50>[0-9.]+)/(?P<p95>[0-9.]+)\s+\(p50/p95\)\s+"
    r"upd/lay/ren=(?P<upd>[0-9.]+)/(?P<lay>[0-9.]+)/(?P<ren>[0-9.]+)\s+"
    r"draws=(?P<draws>\d+)\s+text_draws=(?P<text_draws>\d+)\s+"
    r"vram_mb=(?P<vram_mb>[0-9.]+)\s+textures=(?P<textures>\d+)"
)
PRIVATE_IP_RE = re.compile(
    r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|"
    r"192\.168\.\d{1,3}\.\d{1,3}|"
    r"172\.(?:1[6-9]|2\d|3[0-1])\.\d{1,3}\.\d{1,3}|"
    r"100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3})(?::\d{1,5})?\b"
)
HOME_PATH_RE = re.compile(r"/(?:home|Users)/[^/\s\"']+/")


def sanitize_text(text: str) -> str:
    """Redact private LAN/Tailscale IPs and personal home directory paths."""
    out = PRIVATE_IP_RE.sub("<lan-host>", text)
    out = HOME_PATH_RE.sub("/home/user/", out)
    return out


def sanitize_obj(obj: Any) -> Any:
    if isinstance(obj, str):
        return sanitize_text(obj)
    if isinstance(obj, list):
        return [sanitize_obj(v) for v in obj]
    if isinstance(obj, dict):
        redacted: dict[str, Any] = {}
        for k, v in obj.items():
            kl = str(k).lower()
            if any(
                tok in kl
                for tok in ("auth_token", "admin_token", "bearer", "secret", "password", "private_key", "direct_url", "stream_url")
            ):
                redacted[k] = "<redacted>"
            else:
                redacted[k] = sanitize_obj(v)
        return redacted
    return obj


def etc2_expected_bytes(width: int, height: int, levels: int) -> int | None:
    if width <= 0 or height <= 0 or width > 4096 or height > 4096:
        return None
    max_levels = max(width, height).bit_length()
    if levels < 1 or levels > max_levels:
        return None
    total = 0
    w, h = width, height
    for _ in range(levels):
        bx = (w + 3) // 4
        by = (h + 3) // 4
        total += bx * by * 8
        w = max(1, w // 2)
        h = max(1, h // 2)
    return total


def parse_vet2_header(data: bytes) -> dict[str, Any]:
    """Validate a Velvet VET2 ETC2 mip-chain container and compute VRAM savings."""
    if len(data) < VET2_HEADER_BYTES or data[:4] != VET2_MAGIC:
        return {"valid": False, "error": "missing_vet2_magic", "bytes": len(data)}
    ver, fmt, levels, flags, width, height, payload_len = struct.unpack("<BBBBHHI", data[4:16])
    expected = etc2_expected_bytes(width, height, levels)
    valid = (
        ver == VET2_VERSION
        and fmt == VET2_FORMAT_ETC2_RGB8
        and flags == 0
        and expected is not None
        and payload_len == expected
        and len(data) == VET2_HEADER_BYTES + expected
    )
    rgba_bytes = width * height * 4
    rgba_mip_bytes = int(rgba_bytes * (4.0 / 3.0)) if levels > 1 else rgba_bytes
    return {
        "valid": valid,
        "version": ver,
        "format": fmt,
        "levels": levels,
        "flags": flags,
        "width": width,
        "height": height,
        "payload_bytes": payload_len,
        "expected_bytes": expected,
        "rgba8_base_bytes": rgba_bytes,
        "vram_ratio_vs_rgba8_base": round(rgba_bytes / max(payload_len, 1), 2),
        "vram_ratio_vs_rgba8_mip": round(rgba_mip_bytes / max(payload_len, 1), 2),
    }


def parse_velvet_perf_lines(logcat_text: str) -> list[dict[str, Any]]:
    samples: list[dict[str, Any]] = []
    for line in logcat_text.splitlines():
        m = VELVET_PERF_RE.search(line)
        if not m:
            continue
        samples.append(
            {
                "fps": float(m.group("fps")),
                "frame_p50_ms": float(m.group("p50")),
                "frame_p95_ms": float(m.group("p95")),
                "upd_ms": float(m.group("upd")),
                "lay_ms": float(m.group("lay")),
                "ren_ms": float(m.group("ren")),
                "draws": int(m.group("draws")),
                "text_draws": int(m.group("text_draws")),
                "vram_mb": float(m.group("vram_mb")),
                "textures": int(m.group("textures")),
            }
        )
    return samples


def parse_android_meminfo(text: str) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("TOTAL "):
            parts = s.split()
            if len(parts) >= 2 and parts[1].isdigit():
                out["total_pss_kb"] = int(parts[1])
                out["total_pss_mb"] = round(int(parts[1]) / 1024.0, 2)
        elif s.startswith("GL mtrack"):
            parts = s.split()
            if len(parts) >= 3 and parts[2].isdigit():
                out["gl_mtrack_kb"] = int(parts[2])
                out["gl_mtrack_mb"] = round(int(parts[2]) / 1024.0, 2)
        elif s.startswith("Native Heap"):
            parts = s.split()
            if len(parts) >= 3 and parts[2].isdigit():
                out["native_heap_pss_kb"] = int(parts[2])
        elif s.startswith("Dalvik Heap"):
            parts = s.split()
            if len(parts) >= 3 and parts[2].isdigit():
                out["dalvik_heap_pss_kb"] = int(parts[2])
    return out


def evaluate_android_safety(power_out: str, window_out: str, audio_out: str, cec_out: str) -> dict[str, Any]:
    """Determine whether an Android TV / Fire TV device is safe for interactive QA."""
    wakefulness = "unknown"
    m_wake = re.search(r"mWakefulness=(\w+)", power_out)
    if m_wake:
        wakefulness = m_wake.group(1)

    focused_app = ""
    m_focus = re.search(r"mCurrentFocus=Window\{[^}]*\s+([^\s}]+)\}", window_out)
    if m_focus:
        focused_app = m_focus.group(1)
    else:
        m_fapp = re.search(r"mFocusedApp=.*?\s([a-zA-Z0-9_.-]+/[a-zA-Z0-9_.$]+)", window_out)
        if m_fapp:
            focused_app = m_fapp.group(1)

    active_media_tracks = []
    for line in audio_out.splitlines():
        if "state:started" in line and ("USAGE_MEDIA" in line or "CONTENT_TYPE_MOVIE" in line):
            active_media_tracks.append(line.strip()[:120])

    is_velvet_focused = "tv.getvelvet" in focused_app
    other_media_active = (
        wakefulness == "Awake"
        and bool(focused_app)
        and not is_velvet_focused
        and ("CONTENT_TYPE_MOVIE" in audio_out or any("USAGE_MEDIA" in t for t in active_media_tracks))
    )

    cec_phys = ""
    m_phys = re.search(r"mDeviceInfo:.*?physical_address:\s*(0x[0-9a-fA-F]+)", cec_out)
    if m_phys:
        cec_phys = m_phys.group(1).lower()
    is_cec_dongle = bool(cec_phys and cec_phys != "0x0000")

    reasons: list[str] = []
    if other_media_active:
        reasons.append(f"active_media_in_other_app:{focused_app}")
    if wakefulness != "Awake":
        reasons.append(f"device_not_awake:{wakefulness}")
    if is_cec_dongle and wakefulness != "Awake":
        reasons.append(f"cec_dongle_wakeup_risk:{cec_phys}")
    if not is_velvet_focused and wakefulness == "Awake" and not other_media_active:
        reasons.append(f"velvet_not_foreground:{focused_app or 'unknown'}")

    return {
        "wakefulness": wakefulness,
        "focused_app": focused_app,
        "is_velvet_focused": is_velvet_focused,
        "active_media_track_count": len(active_media_tracks),
        "other_media_active": other_media_active,
        "cec_physical_address": cec_phys or None,
        "is_cec_dongle": is_cec_dongle,
        "safe_for_input_now": wakefulness == "Awake" and is_velvet_focused and not other_media_active,
        "guard_reasons": reasons,
    }


def run_cmd(cmd: list[str], timeout: int = 25, stdin_text: str | None = None) -> tuple[int, str, str]:
    try:
        proc = subprocess.run(
            cmd,
            input=stdin_text,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout, proc.stderr
    except subprocess.TimeoutExpired:
        return 124, "", f"timeout after {timeout}s"
    except FileNotFoundError as exc:
        return 127, "", str(exc)


def http_json(url: str, method: str = "GET", body: dict[str, Any] | None = None, timeout: int = 20) -> tuple[int, dict[str, str], bytes, float]:
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {"Content-Type": "application/json"} if body is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, raw, (time.perf_counter() - t0) * 1000.0
    except urllib.error.HTTPError as err:
        return err.code, {k.lower(): v for k, v in err.headers.items()}, err.read(), (time.perf_counter() - t0) * 1000.0
    except Exception as exc:
        return 0, {}, str(exc).encode("utf-8"), (time.perf_counter() - t0) * 1000.0


def probe_brain(brain_url: str, device_ids: dict[str, str] | None = None) -> dict[str, Any]:
    base = brain_url.rstrip("/")
    report: dict[str, Any] = {"ok": False}

    st, _, raw, ms = http_json(f"{base}/health")
    if st != 200:
        report["health"] = {"status": st, "latency_ms": round(ms, 1), "error": raw.decode("utf-8", "replace")[:200]}
        return report

    health = json.loads(raw)
    report["health"] = {
        "status": st,
        "latency_ms": round(ms, 1),
        "version": health.get("version"),
        "ranker": health.get("ranker"),
        "plugin_count": health.get("plugin_count"),
        "uptime_secs": health.get("uptime_secs"),
    }

    st_h, _, raw_h, ms_h = http_json(f"{base}/api/v1/home")
    poster_path = None
    sample_movie = None
    if st_h == 200:
        home = json.loads(raw_h)
        rails = home.get("rails", [])
        report["home"] = {"status": st_h, "latency_ms": round(ms_h, 1), "rail_count": len(rails), "bytes": len(raw_h)}
        for rail in rails:
            for item in rail.get("items", []):
                if not poster_path and item.get("poster_path"):
                    poster_path = item["poster_path"]
                if not sample_movie and item.get("kind") == "movie" and item.get("ids", {}).get("imdb"):
                    sample_movie = item
            if poster_path and sample_movie:
                break
    else:
        report["home"] = {"status": st_h, "latency_ms": round(ms_h, 1)}

    if poster_path:
        art_rel = poster_path if poster_path.startswith("/api/v1/artwork/") else f"/api/v1/artwork/poster/{poster_path.lstrip('/')}"
        st_j, hdr_j, raw_j, ms_j = http_json(f"{base}{art_rel}")
        sep = "&" if "?" in art_rel else "?"
        st_e, hdr_e, raw_e, ms_e = http_json(f"{base}{art_rel}{sep}fmt=etc2")
        vet2 = parse_vet2_header(raw_e) if st_e == 200 else {"valid": False, "status": st_e}
        report["artwork_vet2"] = {
            "jpeg_status": st_j,
            "jpeg_bytes": len(raw_j),
            "jpeg_latency_ms": round(ms_j, 1),
            "etc2_status": st_e,
            "etc2_content_type": hdr_e.get("content-type"),
            "etc2_bytes": len(raw_e),
            "etc2_latency_ms": round(ms_e, 1),
            "vet2": vet2,
        }

    if sample_movie:
        resolve_targets: list[tuple[str, str | None]] = [("neutral", None)]
        for label, did in (device_ids or {}).items():
            if did:
                resolve_targets.append((label, did))
        resolve_results: dict[str, Any] = {}
        for label, did in resolve_targets:
            body: dict[str, Any] = {
                "media_id": sample_movie["id"],
                "ids": sample_movie["ids"],
                "kind": "movie",
                "title": sample_movie.get("title", ""),
                "year": sample_movie.get("year"),
            }
            if did:
                body["device_id"] = did
            st_r, _, raw_r, ms_r = http_json(f"{base}/api/v1/streams/resolve", method="POST", body=body, timeout=30)
            entry: dict[str, Any] = {"status": st_r, "latency_ms": round(ms_r, 1)}
            if st_r == 200:
                res = json.loads(raw_r)
                cands = res.get("candidates", [])
                badges: dict[str, int] = {}
                for c in cands:
                    b = str(c.get("optical_badge") or "none")
                    badges[b] = badges.get(b, 0) + 1
                entry["elapsed_ms"] = res.get("elapsed_ms")
                entry["candidate_count"] = len(cands)
                entry["optical_badges"] = badges
                if cands:
                    top = cands[0]
                    entry["top_candidate"] = {
                        "score": top.get("score"),
                        "print": top.get("print"),
                        "optical_badge": top.get("optical_badge"),
                        "parsed": top.get("parsed"),
                    }
            resolve_results[label] = entry
        report["streams_resolve"] = resolve_results

        st_s, _, raw_s, ms_s = http_json(
            f"{base}/api/v1/subtitles/search",
            method="POST",
            body={
                "media_id": sample_movie["id"],
                "ids": sample_movie["ids"],
                "kind": "movie",
                "title": sample_movie.get("title", ""),
                "languages": ["en"],
            },
            timeout=20,
        )
        sub_entry: dict[str, Any] = {"status": st_s, "latency_ms": round(ms_s, 1)}
        if st_s == 200:
            sres = json.loads(raw_s)
            sub_entry["result_count"] = len(sres.get("subtitles", []))
        report["subtitles_search"] = sub_entry

    report["ok"] = (
        report["health"]["status"] == 200
        and report.get("artwork_vet2", {}).get("vet2", {}).get("valid", False)
    )
    return report


def adb_shell(serial: str, script: str, timeout: int = 20) -> tuple[int, str, str]:
    return run_cmd(["adb", "-s", serial, "shell", script], timeout=timeout)


def probe_android_tv(
    label: str,
    serial: str,
    allow_input: bool = False,
    allow_wake: bool = False,
    force_interrupt: bool = False,
) -> dict[str, Any]:
    report: dict[str, Any] = {"label": label, "reachable": False, "mode": "read_only"}

    if ":" in serial:
        run_cmd(["adb", "connect", serial], timeout=8)

    rc, state_out, err = run_cmd(["adb", "-s", serial, "get-state"], timeout=8)
    if rc != 0 or state_out.strip() != "device":
        report["error"] = (err or state_out).strip() or "adb_unreachable"
        return report
    report["reachable"] = True

    _, props_out, _ = adb_shell(
        serial,
        "getprop ro.product.model; getprop ro.product.device; getprop ro.product.cpu.abilist; "
        "getprop ro.build.version.release; getprop ro.build.version.sdk",
    )
    plines = [ln.strip() for ln in props_out.splitlines()]
    report["hardware"] = {
        "model": plines[0] if len(plines) > 0 else "",
        "device": plines[1] if len(plines) > 1 else "",
        "abis": plines[2] if len(plines) > 2 else "",
        "android_release": plines[3] if len(plines) > 3 else "",
        "sdk_int": int(plines[4]) if len(plines) > 4 and plines[4].isdigit() else None,
    }

    _, power_out, _ = adb_shell(serial, 'dumpsys power | grep -E "mWakefulness=|Display Power:" | head -n 6')
    _, window_out, _ = adb_shell(serial, 'dumpsys window | grep -E "mCurrentFocus|mFocusedApp" | head -n 6')
    _, audio_out, _ = adb_shell(serial, 'dumpsys audio | grep -E "Active playback|state:started" | head -n 12')
    _, cec_out, _ = adb_shell(
        serial,
        'dumpsys hdmi_control | grep -iE "mPowerStatus|mDeviceInfo|physical_address|mArcEstablished|earc_enabled" | head -n 16',
    )
    safety = evaluate_android_safety(power_out, window_out, audio_out, cec_out)
    report["safety"] = safety

    _, pkg_out, _ = adb_shell(
        serial,
        'dumpsys package tv.getvelvet | grep -E "versionName|versionCode|lastUpdateTime|primaryCpuAbi" | head -n 8; '
        'APK=$(pm path tv.getvelvet | sed "s/package://"); '
        'echo "APK_PATH=$APK"; '
        'if [ -n "$APK" ]; then '
        '  sha256sum "$APK"; '
        '  if command -v unzip >/dev/null 2>&1; then '
        '    echo "UNZIP_OK=1"; '
        '    unzip -l "$APK" 2>/dev/null | grep -E "libvelvet_engine\\.so|assets/licenses/"; '
        '  else '
        '    echo "UNZIP_OK=0"; '
        '    grep -ao "libvelvet_engine\\.so" "$APK" 2>/dev/null | head -n 1; '
        '    grep -ao "assets/licenses/LICENSE" "$APK" 2>/dev/null | head -n 1; '
        '  fi; '
        'fi',
    )
    pkg_info: dict[str, Any] = {"installed": "versionName=" in pkg_out, "has_native_engine": False, "licenses_staged": False}
    for ln in pkg_out.splitlines():
        s = ln.strip()
        if "versionName=" in s:
            pkg_info["version_name"] = s.split("versionName=", 1)[1].split()[0]
        elif "lastUpdateTime=" in s:
            pkg_info["last_update_time"] = s.split("lastUpdateTime=", 1)[1].strip()
        elif "primaryCpuAbi=" in s:
            pkg_info["primary_cpu_abi"] = s.split("primaryCpuAbi=", 1)[1].strip()
        elif re.match(r"^[0-9a-f]{64}\s+/", s):
            pkg_info["apk_sha256"] = s.split()[0]
        elif "libvelvet_engine.so" in s:
            pkg_info["has_native_engine"] = True
        elif "assets/licenses/LICENSE" in s:
            pkg_info["licenses_staged"] = True
    report["package"] = pkg_info

    _, disp_out, _ = adb_shell(
        serial,
        'dumpsys display | grep -E "DisplayModeRecord|supportedModes|supportedHdrTypes|mActiveModeId" | head -n 16',
    )
    modes = sorted(set(re.findall(r"width=(\d+),\s*height=(\d+),\s*fps=([0-9.]+)", disp_out)))
    report["display"] = {
        "modes": [{"width": int(w), "height": int(h), "fps": round(float(f), 2)} for w, h, f in modes],
        "hdr_lines": [ln.strip()[:160] for ln in disp_out.splitlines() if "Hdr" in ln][:4],
    }

    _, ap_out, _ = adb_shell(
        serial,
        'dumpsys media.audio_policy | grep -iE "AUDIO_DEVICE_OUT_SPDIF|AUDIO_DEVICE_OUT_HDMI|AUDIO_FORMAT_(AC3|E_AC3|DTS|DTS_HD|TRUEHD|DOLBY)" | sort -u | head -n 30',
    )
    _, af_out, _ = adb_shell(
        serial,
        'dumpsys media.audio_flinger | grep -iE "spdif mode|hdmi arc mode|Audio I2S to HDMITX Format|HDMI audio codec" | head -n 12',
    )
    _, codecs_out, _ = adb_shell(
        serial,
        'grep -ihE "video/hevc|video/av01|video/dolby-vision|audio/ac3|audio/eac3|audio/vnd\\.dts|audio/true-hd" /etc/media_codecs*.xml /vendor/etc/media_codecs*.xml 2>/dev/null | sort -u | head -n 30',
    )
    report["audio_and_codecs"] = {
        "audio_policy_formats": sorted(set(re.findall(r"AUDIO_FORMAT_[A-Z0-9_]+", ap_out))),
        "audio_policy_outputs": sorted(set(re.findall(r"AUDIO_DEVICE_OUT_[A-Z0-9_]+", ap_out))),
        "audio_flinger_notes": [ln.strip()[:160] for ln in af_out.splitlines() if ln.strip()][:8],
        "hw_video_hevc": "video/hevc" in codecs_out,
        "hw_video_av1": "video/av01" in codecs_out,
        "hw_video_dolby_vision": "video/dolby-vision" in codecs_out,
        "hw_audio_ac3": "audio/ac3" in codecs_out or "AUDIO_FORMAT_AC3" in ap_out,
        "hw_audio_eac3": "audio/eac3" in codecs_out or "AUDIO_FORMAT_E_AC3" in ap_out,
        "hw_audio_dts": "audio/vnd.dts" in codecs_out or "AUDIO_FORMAT_DTS" in ap_out,
    }

    _, mem_out, _ = adb_shell(serial, "dumpsys meminfo tv.getvelvet 2>/dev/null | head -n 35")
    report["meminfo"] = parse_android_meminfo(mem_out)

    # Optional non-destructive D-pad browse sweep ONLY if safe and explicitly requested
    can_sweep = allow_input and (safety["safe_for_input_now"] or (force_interrupt and not safety["is_cec_dongle"]))
    if allow_input and allow_wake and safety["wakefulness"] != "Awake" and not safety["other_media_active"]:
        adb_shell(serial, "input keyevent KEYCODE_WAKEUP && sleep 1 && am start -n tv.getvelvet/.MainActivity")
        time.sleep(2.5)
        can_sweep = True

    if can_sweep:
        report["mode"] = "interactive_browse_sweep"
        adb_shell(serial, "logcat -c")
        for key in (
            "KEYCODE_DPAD_RIGHT",
            "KEYCODE_DPAD_RIGHT",
            "KEYCODE_DPAD_RIGHT",
            "KEYCODE_DPAD_DOWN",
            "KEYCODE_DPAD_RIGHT",
            "KEYCODE_DPAD_LEFT",
            "KEYCODE_DPAD_UP",
            "KEYCODE_DPAD_LEFT",
            "KEYCODE_DPAD_LEFT",
        ):
            adb_shell(serial, f"input keyevent {key}")
            time.sleep(0.22)
        time.sleep(2.2)

    _, log_out, _ = adb_shell(
        serial,
        "logcat -d -v time -s VelvetPerf:V VelvetState:V VelvetEngineView:V VelvetBoot:V VelvetMain:V VelvetNative:V AndroidRuntime:E DEBUG:F | tail -n 160",
    )
    perf_samples = parse_velvet_perf_lines(log_out)
    etc2_enabled = None
    for ln in log_out.splitlines():
        m_etc2 = re.search(r"etc2=(true|false)", ln)
        if m_etc2:
            etc2_enabled = m_etc2.group(1) == "true"

    velvet_crashes = [
        ln.strip()[:200]
        for ln in log_out.splitlines()
        if ("AndroidRuntime" in ln or "DEBUG" in ln) and "tv.getvelvet" in ln
    ]
    state_events = []
    for ln in log_out.splitlines():
        if "VelvetState" in ln and "{" in ln:
            try:
                state_events.append(json.loads(ln[ln.index("{") :]))
            except Exception:
                pass

    report["telemetry"] = {
        "etc2_enabled_in_logcat": etc2_enabled,
        "perf_sample_count": len(perf_samples),
        "perf_samples": perf_samples[-6:],
        "state_events": state_events[-10:],
        "velvet_crash_count": len(velvet_crashes),
        "velvet_crashes": velvet_crashes[:5],
    }
    report["ok"] = report["reachable"] and pkg_info["installed"] and len(velvet_crashes) == 0
    return report


def ssh_webos(host: str, port: int, user: str, key: str | None, remote_cmd: str, stdin_text: str | None = None, timeout: int = 25) -> tuple[int, str, str]:
    cmd = [
        "ssh",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=6",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-p",
        str(port),
    ]
    if key:
        cmd.extend(["-i", key])
    if port == 9922:
        cmd.extend(["-o", "PubkeyAcceptedAlgorithms=+ssh-rsa", "-o", "HostKeyAlgorithms=+ssh-rsa"])
    cmd.append(f"{user}@{host}")
    cmd.append(remote_cmd)
    return run_cmd(cmd, timeout=timeout, stdin_text=stdin_text)


def local_webos_hashes(version: str | None) -> tuple[dict[str, str], str | None]:
    """Hashes of the bundle this checkout would install, stamped with the TV's own version."""
    with tempfile.TemporaryDirectory() as tmp:
        cmd = [sys.executable, str(STAGE_WEB_TV), "--platform", "webos", "--out", tmp]
        if version and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
            cmd += ["--version", version]
        rc, _, err = run_cmd(cmd, timeout=60)
        if rc != 0:
            return {}, err.strip() or "staging the local webOS bundle failed"
        root = Path(tmp)
        return {
            p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in sorted(root.rglob("*"))
            if p.is_file()
        }, None


WEBOS_CDP_INSPECT_SCRIPT = r'''
import base64, glob, json, os, socket, struct, sys, time, urllib.request

allow_input = sys.argv[1] == "1"
result = {"cdp_available": False}

try:
    targets = json.loads(urllib.request.urlopen("http://127.0.0.1:9998/json", timeout=3).read())
except Exception as exc:
    result["error"] = f"cdp_unavailable:{exc}"
    print(json.dumps(result))
    sys.exit(0)

velvet_target = next((t for t in targets if "tv.getvelvet" in (t.get("url") or "") or t.get("description") == "tv.getvelvet"), None)
if not velvet_target:
    result["error"] = "velvet_cdp_target_not_found"
    print(json.dumps(result))
    sys.exit(0)

result["cdp_available"] = True
ws_url = velvet_target["webSocketDebuggerUrl"]
path = ws_url.split("127.0.0.1:9998", 1)[1]
s = socket.create_connection(("127.0.0.1", 9998), timeout=20)
key = base64.b64encode(b"velvet-qa-matrix").decode()
s.sendall((
    f"GET {path} HTTP/1.1\r\n"
    "Host: 127.0.0.1:9998\r\n"
    "Upgrade: websocket\r\n"
    "Connection: Upgrade\r\n"
    f"Sec-WebSocket-Key: {key}\r\n"
    "Sec-WebSocket-Version: 13\r\n\r\n"
).encode())
resp = b""
while b"\r\n\r\n" not in resp:
    resp += s.recv(4096)

msg_id = 0
exceptions = []

def cdp(method, params=None):
    global msg_id
    msg_id += 1
    mid = msg_id
    data = json.dumps({"id": mid, "method": method, "params": params or {}}).encode()
    mask = b"\x33\xcc\x55\xaa"
    hdr = bytearray([0x81])
    n = len(data)
    if n < 126:
        hdr.append(0x80 | n)
    elif n < 65536:
        hdr.append(0x80 | 126)
        hdr.extend(struct.pack("!H", n))
    else:
        hdr.append(0x80 | 127)
        hdr.extend(struct.pack("!Q", n))
    hdr.extend(mask)
    s.sendall(bytes(hdr) + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))
    while True:
        def readn(k):
            buf = b""
            while len(buf) < k:
                chunk = s.recv(k - len(buf))
                if not chunk:
                    raise EOFError()
                buf += chunk
            return buf
        h = readn(2)
        op = h[0] & 0x0f
        length = h[1] & 0x7f
        if length == 126:
            length = struct.unpack("!H", readn(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", readn(8))[0]
        payload = readn(length)
        if op == 8:
            raise RuntimeError("ws closed")
        if op != 1:
            continue
        obj = json.loads(payload.decode("utf-8", "replace"))
        if obj.get("method") == "Runtime.exceptionThrown":
            exceptions.append(obj.get("params"))
        if obj.get("id") == mid:
            return obj

def eval_js(expr):
    return cdp("Runtime.evaluate", {"expression": expr, "returnByValue": True}).get("result", {}).get("result", {}).get("value")

def send_key(k, vk, hold_ms=0):
    cdp("Input.dispatchKeyEvent", {"type": "rawKeyDown", "key": k, "code": k, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk})
    if hold_ms > 0:
        time.sleep(hold_ms / 1000.0)
    cdp("Input.dispatchKeyEvent", {"type": "keyUp", "key": k, "code": k, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk})

cdp("Runtime.enable")

result["runtime"] = eval_js("""(() => {
  const st = getComputedStyle(document.documentElement);
  const simdProbe = new Uint8Array([
    0x00,0x61,0x73,0x6d,0x01,0x00,0x00,0x00,
    0x01,0x05,0x01,0x60,0x00,0x01,0x7b,
    0x03,0x02,0x01,0x00,
    0x0a,0x0a,0x01,0x08,0x00,0x41,0x00,0xfd,0x0f,0xfd,0x62,0x0b
  ]);
  const v = document.createElement("video");
  const can = (m) => { try { return v.canPlayType(m) || ""; } catch (_) { return "err"; } };
  const nav = performance.getEntriesByType("navigation")[0];
  return {
    v3_tokens: {
      obsidian: st.getPropertyValue("--obsidian").trim(),
      espresso: st.getPropertyValue("--espresso").trim(),
      basalt: st.getPropertyValue("--basalt").trim(),
      focus_ring: st.getPropertyValue("--focus-ring").trim(),
      dye_with: st.getPropertyValue("--dye-with").trim(),
      legacy_champagne_absent: !st.getPropertyValue("--accent").trim().includes("e9dabb"),
    },
    fonts_loaded: document.fonts ? Array.from(document.fonts).filter(f => f.status === "loaded").map(f => `${f.family}:${f.weight}`) : [],
    wasm_simd_supported: typeof WebAssembly !== "undefined" && WebAssembly.validate(simdProbe),
    abi_version: window.VELVET_ABI ? window.VELVET_ABI.ABI_VERSION : null,
    brain_persistence: {
      url_saved: Boolean(localStorage.getItem("velvet_brain_url_v2")),
      brain_id_saved: Boolean(localStorage.getItem("velvet_brain_id_v2")),
      home_cache_bytes: (localStorage.getItem("velvet_home_cache_v2") || "").length,
      setup_overlay_hidden: Boolean(document.getElementById("setup-overlay") && document.getElementById("setup-overlay").hidden),
    },
    dom: {
      cards: document.querySelectorAll("#wall-grid > *").length,
      imgs: document.querySelectorAll("img").length,
      imgs_loaded: Array.from(document.querySelectorAll("img")).filter(i => i.complete && i.naturalWidth > 0).length,
    },
    starfish_codecs: {
      hevc_10bit: can('video/mp4; codecs="hvc1.2.4.L153.B0"'),
      av1_10bit: can('video/mp4; codecs="av01.0.12M.10"'),
      ac3: can('audio/mp4; codecs="ac-3"'),
      eac3: can('audio/mp4; codecs="ec-3"'),
      dts: can('audio/mp4; codecs="dtsc"'),
      opus: can('audio/mp4; codecs="opus"'),
      flac: can('audio/mp4; codecs="flac"'),
    },
    boot_ms: nav ? {
      dom_content_loaded: Math.round(nav.domContentLoadedEventEnd),
      load_event_end: Math.round(nav.loadEventEnd),
      uptime_secs: Math.round(performance.now() / 1000),
    } : null,
  };
})()""")

if allow_input:
    eval_js("window.__qaOrigNav = window.VelvetNavSounds && window.VelvetNavSounds.play; if (window.VelvetNavSounds) window.VelvetNavSounds.play = () => {};")
    def ui_state():
        return eval_js("""(() => {
          const vis = {};
          for (const id of ["view-browse", "view-detail", "view-series", "view-settings", "modal-picker", "drawer"]) {
            const el = document.getElementById(id);
            if (el) vis[id] = !el.hidden && getComputedStyle(el).display !== "none";
          }
          const focused = document.querySelector(".focused");
          return {
            input_mode: document.body.getAttribute("data-input"),
            vis,
            focused_zone: focused && focused.dataset ? `${focused.dataset.z}:${focused.dataset.i}` : "",
            picker_count: document.querySelectorAll("#picker-list > *").length,
          };
        })()""")

    st0 = ui_state()
    if not st0["focused_zone"].startswith("3:"):
        send_key("ArrowDown", 40)
        time.sleep(0.25)

    eval_js("""(() => {
      window.__qaFirstCard = document.querySelector("#wall-grid > *");
      window.__qaRaf = { deltas: [], running: true, last: performance.now(), longTasks: 0, maxLongMs: 0 };
      if (typeof PerformanceObserver !== "undefined") {
        try {
          window.__qaObs = new PerformanceObserver((list) => {
            for (const e of list.getEntries()) {
              window.__qaRaf.longTasks++;
              if (e.duration > window.__qaRaf.maxLongMs) window.__qaRaf.maxLongMs = Math.round(e.duration * 10) / 10;
            }
          });
          window.__qaObs.observe({ entryTypes: ["longtask"] });
        } catch (_) {}
      }
      const tick = (now) => {
        window.__qaRaf.deltas.push(now - window.__qaRaf.last);
        window.__qaRaf.last = now;
        if (window.__qaRaf.running) requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
    })()""")

    for k, vk in [("ArrowRight", 39)] * 4 + [("ArrowLeft", 37)] * 3:
        send_key(k, vk)
        time.sleep(0.18)
    time.sleep(0.3)

    scroll_perf = eval_js("""(() => {
      window.__qaRaf.running = false;
      if (window.__qaObs) window.__qaObs.disconnect();
      const s = window.__qaRaf.deltas.slice(2).sort((a, b) => a - b);
      const pct = (p) => s.length ? Math.round(s[Math.min(s.length - 1, Math.floor(s.length * p))] * 100) / 100 : 0;
      const mean = s.length ? Math.round((s.reduce((a, b) => a + b, 0) / s.length) * 100) / 100 : 0;
      return {
        dom_node_retained: document.querySelector("#wall-grid > *") === window.__qaFirstCard,
        samples: s.length,
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        max_ms: s.length ? Math.round(s[s.length - 1] * 100) / 100 : 0,
        fps: mean > 0 ? Math.round((1000 / mean) * 10) / 10 : 0,
        long_tasks: window.__qaRaf.longTasks,
        max_long_task_ms: window.__qaRaf.maxLongMs,
      };
    })()""")

    cdp("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": 420, "y": 420})
    time.sleep(0.06)
    cdp("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": 540, "y": 480})
    time.sleep(0.15)
    mode_pointer = ui_state()["input_mode"]
    send_key("ArrowRight", 39)
    time.sleep(0.15)
    mode_dpad = ui_state()["input_mode"]

    eval_js("if (window.VelvetNavSounds && window.__qaOrigNav) window.VelvetNavSounds.play = window.__qaOrigNav;")
    result["sweep"] = {
        "scroll_perf": scroll_perf,
        "modality_latch": {"after_pointer": mode_pointer, "after_dpad": mode_dpad},
    }

result["js_exception_count"] = len(exceptions)
s.close()

for p in glob.glob("/proc/[0-9]*/cmdline"):
    try:
        cmd = open(p, "rb").read().decode("utf-8", "replace")
        if "app-id=tv.getvelvet" in cmd:
            pid = int(p.split("/")[2])
            st = open(f"/proc/{pid}/status").read()
            rss_kb = 0
            peak_kb = 0
            for ln in st.splitlines():
                if ln.startswith("VmRSS:"):
                    rss_kb = int(ln.split()[1])
                elif ln.startswith("VmPeak:"):
                    peak_kb = int(ln.split()[1])
            result["renderer"] = {
                "pid": pid,
                "vm_rss_mb": round(rss_kb / 1024.0, 2),
                "vm_peak_mb": round(peak_kb / 1024.0, 2),
                "proc_mtime": int(os.stat(f"/proc/{pid}").st_mtime),
            }
            break
    except Exception:
        pass

print(json.dumps(result))
'''


def probe_webos(
    host: str,
    port: int,
    user: str,
    key: str | None,
    allow_input: bool = False,
) -> dict[str, Any]:
    report: dict[str, Any] = {"reachable": False, "mode": "interactive_cdp_sweep" if allow_input else "read_only"}

    remote_probe = (
        'echo "===SYS==="; luna-send -n 1 luna://com.webos.service.tv.systemproperty/getSystemInfo '
        '\'{"keys":["modelName","firmwareVersion","UHD","sdkVersion","boardType"]}\' 2>/dev/null || true; '
        'echo "===SOUND==="; luna-send -n 1 luna://com.webos.settingsservice/getSystemSettings '
        '\'{"category":"sound","keys":["soundOutput","soundOutputDigital","eArcSupport"]}\' 2>/dev/null || true; '
        'echo "===CFG==="; luna-send -n 1 luna://com.webos.service.config/getConfigs '
        '\'{"configNames":["tv.model.supportHDR","tv.model.supportDolbyVisionHDR","tv.model.supportOpticalJack","tv.hw.ddrSize"]}\' 2>/dev/null || true; '
        'echo "===POWER==="; luna-send -n 1 luna://com.webos.service.tvpower/power/getPowerState \'{}\' 2>/dev/null || true; '
        'echo "===FG==="; luna-send -n 1 luna://com.webos.applicationManager/getForegroundAppInfo \'{}\' 2>/dev/null || true; '
        f'echo "===APPINFO==="; cat {shlex.quote(WEBOS_REMOTE_APP_DIR + "/appinfo.json")} 2>/dev/null || true; '
        f'echo "===HASHES==="; (cd {shlex.quote(WEBOS_REMOTE_APP_DIR)} && find . -type f | sort | xargs sha256sum) 2>/dev/null || true; '
        f'echo "===MTIME==="; stat -c %Y {shlex.quote(WEBOS_REMOTE_APP_DIR + "/js/app.js")} 2>/dev/null || echo 0'
    )
    rc, out, err = ssh_webos(host, port, user, key, remote_probe, timeout=20)
    if rc != 0:
        report["error"] = err.strip() or f"ssh_failed_rc_{rc}"
        return report
    report["reachable"] = True

    sections: dict[str, str] = {}
    cur = ""
    buf: list[str] = []
    for ln in out.splitlines():
        if ln.startswith("===") and ln.endswith("==="):
            if cur:
                sections[cur] = "\n".join(buf).strip()
            cur = ln.strip("=")
            buf = []
        else:
            buf.append(ln)
    if cur:
        sections[cur] = "\n".join(buf).strip()

    def parse_json_block(name: str) -> dict[str, Any]:
        raw = sections.get(name, "")
        try:
            return json.loads(raw) if raw else {}
        except Exception:
            return {"raw": raw[:200]}

    report["system_info"] = parse_json_block("SYS")
    report["sound_settings"] = parse_json_block("SOUND").get("settings", {})
    report["hardware_config"] = parse_json_block("CFG").get("configs", {})
    report["power_state"] = parse_json_block("POWER")
    report["foreground_app"] = parse_json_block("FG")
    appinfo = parse_json_block("APPINFO")
    report["installed_version"] = appinfo.get("version")

    remote_hashes: dict[str, str] = {}
    for ln in sections.get("HASHES", "").splitlines():
        parts = ln.strip().split()
        if len(parts) == 2 and len(parts[0]) == 64:
            rel = parts[1].lstrip("./")
            remote_hashes[rel] = parts[0]

    local_hashes, stage_error = local_webos_hashes(report["installed_version"])
    mismatches = []
    missing_remote = []
    for rel, lhash in local_hashes.items():
        if rel == "appinfo.json":
            continue
        rhash = remote_hashes.get(rel)
        if rhash is None:
            missing_remote.append(rel)
        elif rhash != lhash:
            mismatches.append(rel)

    report["bundle_integrity"] = {
        "local_files_checked": max(0, len(local_hashes) - 1),
        "remote_files_found": len(remote_hashes),
        "missing_files": missing_remote,
        "mismatched_files": mismatches,
        "exact_match": stage_error is None and len(missing_remote) == 0 and len(mismatches) == 0 and len(remote_hashes) > 0,
    }
    if stage_error:
        report["bundle_integrity"]["stage_error"] = stage_error

    app_mtime = int(sections.get("MTIME", "0").strip() or "0")
    rc_cdp, out_cdp, err_cdp = ssh_webos(
        host,
        port,
        user,
        key,
        f"python3 - {'1' if allow_input else '0'}",
        stdin_text=WEBOS_CDP_INSPECT_SCRIPT,
        timeout=30,
    )
    if rc_cdp == 0 and out_cdp.strip():
        try:
            cdp_data = json.loads(out_cdp.strip().splitlines()[-1])
            proc_mtime = cdp_data.get("renderer", {}).get("proc_mtime", 0)
            if proc_mtime and app_mtime:
                cdp_data["stale_renderer_detected"] = proc_mtime + 2 < app_mtime
            report["cdp"] = cdp_data
        except Exception as exc:
            report["cdp"] = {"cdp_available": False, "error": f"parse_failed:{exc}"}
    else:
        report["cdp"] = {"cdp_available": False, "error": err_cdp.strip()[:200]}

    cdp_ok = (
        report["cdp"].get("cdp_available")
        and report["cdp"].get("js_exception_count", 1) == 0
        and report["cdp"].get("runtime", {}).get("v3_tokens", {}).get("legacy_champagne_absent", False)
    )
    report["ok"] = report["reachable"] and report["bundle_integrity"]["exact_match"] and bool(cdp_ok)
    return report


def render_markdown(report: dict[str, Any]) -> str:
    clean = sanitize_obj(report)
    lines = [
        "# Velvet Physical TV Hardware Verification Report",
        "",
        f"- **Generated (UTC):** `{clean['generated_at']}`",
        f"- **Revision:** `{clean.get('git_head', 'unknown')}`",
        "",
    ]

    if "brain" in clean:
        b = clean["brain"]
        h = b.get("health", {})
        v = b.get("artwork_vet2", {}).get("vet2", {})
        lines.extend(
            [
                "## Velvet Brain",
                f"- `/health`: HTTP `{h.get('status')}` ({h.get('latency_ms')} ms), plugins=`{h.get('plugin_count')}`, ranker=`{h.get('ranker')}`",
                f"- Live `VET2`/`ETC2` artwork: valid=`{v.get('valid')}`, `{v.get('width')}x{v.get('height')}`, levels=`{v.get('levels')}`, payload=`{v.get('payload_bytes')} B` ({v.get('vram_ratio_vs_rgba8_base')}x smaller than base RGBA8)",
                "",
            ]
        )

    for dev in clean.get("android", []):
        hw = dev.get("hardware", {})
        safe = dev.get("safety", {})
        mem = dev.get("meminfo", {})
        tel = dev.get("telemetry", {})
        pkg = dev.get("package", {})
        lines.extend(
            [
                f"## Android / Fire TV: {dev.get('label')} (`{hw.get('model')}` / `{hw.get('device')}`)",
                f"- **OS / ABI:** Android {hw.get('android_release')} (API {hw.get('sdk_int')}), `{hw.get('abis')}`",
                f"- **Mode:** `{dev.get('mode')}` (wakefulness=`{safe.get('wakefulness')}`, guards=`{safe.get('guard_reasons')}`)",
                f"- **Installed APK:** `v{pkg.get('version_name')}`, `libvelvet_engine.so`=`{pkg.get('has_native_engine')}`, licenses=`{pkg.get('licenses_staged')}`",
                f"- **Memory:** TOTAL PSS=`{mem.get('total_pss_mb', 'n/a')} MB`, GL mtrack=`{mem.get('gl_mtrack_mb', 'n/a')} MB`",
                f"- **Telemetry:** `etc2`=`{tel.get('etc2_enabled_in_logcat')}`, `VelvetPerf` samples=`{tel.get('perf_sample_count')}`, crashes=`{tel.get('velvet_crash_count')}`",
                "",
            ]
        )

    if "webos" in clean:
        w = clean["webos"]
        si = w.get("system_info", {})
        bi = w.get("bundle_integrity", {})
        cdp = w.get("cdp", {})
        rt = cdp.get("runtime", {})
        ren = cdp.get("renderer", {})
        lines.extend(
            [
                f"## LG webOS (`{si.get('modelName', 'unknown')}`, SDK `{si.get('sdkVersion', 'unknown')}`)",
                f"- **Bundle integrity:** version=`{w.get('installed_version')}`, exact_match=`{bi.get('exact_match')}` ({bi.get('local_files_checked')} files checked), stale_renderer=`{cdp.get('stale_renderer_detected')}`",
                f"- **Velvet v3 & Wasm32:** tokens=`{rt.get('v3_tokens')}`, SIMD=`{rt.get('wasm_simd_supported')}`, ABI=`{rt.get('abi_version')}`, RSS=`{ren.get('vm_rss_mb')} MB`, JS exceptions=`{cdp.get('js_exception_count')}`",
                f"- **Cold-launch persistence:** `{rt.get('brain_persistence')}`",
                "",
            ]
        )

    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Velvet physical TV hardware verification & telemetry harness")
    parser.add_argument("--brain-url", default=os.environ.get("VELVET_BRAIN_URL", ""), help="Velvet Brain base URL (e.g. http://<host>:7420)")
    parser.add_argument("--firetv", default=os.environ.get("VELVET_FIRETV_ADB", ""), help="Fire TV ADB serial (host:port)")
    parser.add_argument("--chromecast", default=os.environ.get("VELVET_CHROMECAST_ADB", ""), help="Chromecast / Google TV ADB serial (host:port)")
    parser.add_argument("--android", action="append", default=[], help="Extra Android TV target as label=serial")
    parser.add_argument("--webos-host", default=os.environ.get("VELVET_WEBOS_HOST", ""), help="LG webOS TV host/IP")
    parser.add_argument("--webos-port", type=int, default=int(os.environ.get("VELVET_WEBOS_PORT", "22")), help="LG webOS SSH port (default: 22)")
    parser.add_argument("--webos-user", default=os.environ.get("VELVET_WEBOS_USER", "root"), help="LG webOS SSH user (default: root)")
    parser.add_argument("--webos-key", default=os.environ.get("VELVET_WEBOS_KEY", ""), help="Path to LG webOS SSH private key")
    parser.add_argument("--allow-input", action="store_true", help="Run non-destructive D-pad / CDP browse sweeps when safety guards pass")
    parser.add_argument("--allow-wake", action="store_true", help="Allow waking asleep Android/Fire TV devices (may trigger HDMI-CEC input switch)")
    parser.add_argument("--force-interrupt", action="store_true", help="Override active-playback guard (use with care)")
    parser.add_argument("--json-out", default="", help="Write full JSON report to this path")
    parser.add_argument("--markdown-out", default="", help="Write sanitized Markdown report to this path")
    parser.add_argument("--no-sanitize", action="store_true", help="Do not sanitize LAN IPs in stdout JSON output")
    args = parser.parse_args(argv)

    if not any([args.brain_url, args.firetv, args.chromecast, args.android, args.webos_host]):
        parser.error("Provide at least one target (--brain-url, --firetv, --chromecast, --android, or --webos-host)")

    _, git_head, _ = run_cmd(["git", "-C", str(REPO_ROOT), "rev-parse", "--short", "HEAD"], timeout=5)
    report: dict[str, Any] = {
        "generated_at": dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z"),
        "git_head": git_head.strip() or "unknown",
        "android": [],
    }

    if args.brain_url:
        report["brain"] = probe_brain(args.brain_url)

    android_targets: list[tuple[str, str]] = []
    if args.firetv:
        android_targets.append(("firetv", args.firetv))
    if args.chromecast:
        android_targets.append(("chromecast", args.chromecast))
    for item in args.android:
        if "=" not in item:
            parser.error(f"--android target must be label=serial, got: {item}")
        lbl, ser = item.split("=", 1)
        android_targets.append((lbl, ser))

    for lbl, ser in android_targets:
        report["android"].append(
            probe_android_tv(
                lbl,
                ser,
                allow_input=args.allow_input,
                allow_wake=args.allow_wake,
                force_interrupt=args.force_interrupt,
            )
        )

    if args.webos_host:
        report["webos"] = probe_webos(
            args.webos_host,
            args.webos_port,
            args.webos_user,
            args.webos_key or None,
            allow_input=args.allow_input,
        )

    out_report = report if args.no_sanitize else sanitize_obj(report)
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(out_report, indent=2) + "\n", encoding="utf-8")
    if args.markdown_out:
        Path(args.markdown_out).write_text(render_markdown(report) + "\n", encoding="utf-8")

    print(json.dumps(out_report, indent=2))

    ok = True
    if "brain" in report:
        ok = ok and bool(report["brain"].get("ok"))
    for dev in report["android"]:
        ok = ok and bool(dev.get("ok"))
    if "webos" in report:
        ok = ok and bool(report["webos"].get("ok"))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
