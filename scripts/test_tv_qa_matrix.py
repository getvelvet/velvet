#!/usr/bin/env python3
"""Unit tests for scripts/tv-qa-matrix.py parsers, safety guards, and sanitizer."""

from __future__ import annotations

import importlib.util
import struct
import sys
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).resolve().parent / "tv-qa-matrix.py"
spec = importlib.util.spec_from_file_location("tv_qa_matrix", MODULE_PATH)
assert spec and spec.loader
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)


class TvQaMatrixTests(unittest.TestCase):
    def test_vet2_header_validation_and_vram_ratio(self) -> None:
        w, h, levels = 300, 450, 9
        expected = qa.etc2_expected_bytes(w, h, levels)
        self.assertEqual(expected, 90912)
        payload = b"\x00" * expected
        blob = b"VET2" + struct.pack("<BBBBHHI", 1, 1, levels, 0, w, h, expected) + payload
        parsed = qa.parse_vet2_header(blob)
        self.assertTrue(parsed["valid"])
        self.assertEqual(parsed["width"], 300)
        self.assertEqual(parsed["height"], 450)
        self.assertEqual(parsed["levels"], 9)
        self.assertAlmostEqual(parsed["vram_ratio_vs_rgba8_base"], 5.94, places=2)

        # Truncated payload must fail validation
        bad = qa.parse_vet2_header(blob[:-4])
        self.assertFalse(bad["valid"])

    def test_velvet_perf_log_parser(self) -> None:
        sample = (
            "12-04 20:10:01.123 I/VelvetPerf(11201): "
            "fps=59.8 frame_ms=4.12/9.85 (p50/p95) upd/lay/ren=0.41/0.82/2.95 "
            "draws=42 text_draws=9 vram_mb=18.4 textures=64\n"
        )
        rows = qa.parse_velvet_perf_lines(sample)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["fps"], 59.8)
        self.assertEqual(rows[0]["frame_p50_ms"], 4.12)
        self.assertEqual(rows[0]["frame_p95_ms"], 9.85)
        self.assertEqual(rows[0]["vram_mb"], 18.4)
        self.assertEqual(rows[0]["textures"], 64)

    def test_meminfo_parser(self) -> None:
        sample = """
        ** MEMINFO in pid 11201 [dev.bread.velvet] **
          Native Heap     7832     7764        0
          Dalvik Heap     5610     5600        0
            GL mtrack    26404    26404        0
                TOTAL    45478    42680      508
        """
        mem = qa.parse_android_meminfo(sample)
        self.assertEqual(mem["total_pss_kb"], 45478)
        self.assertAlmostEqual(mem["total_pss_mb"], 44.41, places=2)
        self.assertEqual(mem["gl_mtrack_kb"], 26404)
        self.assertAlmostEqual(mem["gl_mtrack_mb"], 25.79, places=2)

    def test_active_playback_and_cec_guards(self) -> None:
        # Fire TV actively playing Netflix -> must block interactive input
        fire = qa.evaluate_android_safety(
            power_out="mWakefulness=Awake\nDisplay Power: state=ON",
            window_out="mCurrentFocus=Window{7ce1418 u0 com.netflix.ninja/com.netflix.ninja.MainActivity}",
            audio_out="ID:5959 -- state:started -- attr: usage=USAGE_MEDIA content=CONTENT_TYPE_MOVIE",
            cec_out="mDeviceInfo: CEC: logical_address: 0x00 physical_address: 0x0000",
        )
        self.assertTrue(fire["other_media_active"])
        self.assertFalse(fire["safe_for_input_now"])
        self.assertFalse(fire["is_cec_dongle"])

        # Asleep Chromecast dongle attached to HDMI port 4 -> flags CEC wakeup risk
        cc = qa.evaluate_android_safety(
            power_out="mWakefulness=Asleep",
            window_out="mFocusedApp=ActivityRecord{14d046e u0 dev.bread.velvet/.MainActivity t68}",
            audio_out="",
            cec_out="mDeviceInfo: CEC: logical_address: 0x04 physical_address: 0x4000",
        )
        self.assertFalse(cc["safe_for_input_now"])
        self.assertTrue(cc["is_cec_dongle"])
        self.assertTrue(any("cec_dongle_wakeup_risk" in r for r in cc["guard_reasons"]))

        # Awake TV with Velvet focused and no other media -> safe for input
        ok = qa.evaluate_android_safety(
            power_out="mWakefulness=Awake",
            window_out="mCurrentFocus=Window{abc u0 dev.bread.velvet/dev.bread.velvet.MainActivity}",
            audio_out="",
            cec_out="mDeviceInfo: CEC: logical_address: 0x00 physical_address: 0x0000",
        )
        self.assertTrue(ok["safe_for_input_now"])
        self.assertEqual(ok["guard_reasons"], [])

    def test_sanitizer_redacts_private_ips_paths_and_tokens(self) -> None:
        dirty = {
            "url": "http://192.168.1.50:7420/health",
            "tailscale": "http://100.64.12.34:7420",
            "path": "/".join(["", "home", "example-user", ".config", "velvet", "key"]),
            "admin_token": "super-secret-value",
            "direct_url": "https://debrid.example/secret-file.mkv",
        }
        clean = qa.sanitize_obj(dirty)
        self.assertEqual(clean["url"], "http://<lan-host>/health")
        self.assertEqual(clean["tailscale"], "http://<lan-host>")
        self.assertEqual(clean["path"], "/home/user/.config/velvet/key")
        self.assertEqual(clean["admin_token"], "<redacted>")
        self.assertEqual(clean["direct_url"], "<redacted>")


if __name__ == "__main__":
    unittest.main()
