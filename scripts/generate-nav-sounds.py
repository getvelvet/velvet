#!/usr/bin/env python3
"""Generate Velvet's 6 bundled living-room tile navigation sound assets.

Writes 48 kHz 16-bit stereo PCM WAV files to:
    client-tv/android/app/src/main/res/raw/nav_<name>.wav

These are the exact single-hit masters corresponding to the audition previews.
"""

import math
import os
import wave
import numpy as np

SR = 48000


def attack_env(n: int, attack_s: float) -> np.ndarray:
    """Smooth raised-cosine attack envelope from 0.0 to 1.0."""
    env = np.ones(n, dtype=np.float64)
    k = min(n, int(round(attack_s * SR)))
    if k > 0:
        t = np.arange(k, dtype=np.float64) / SR
        env[:k] = 0.5 * (1.0 - np.cos(np.pi * t / attack_s))
    return env


def fade_out_tail(x: np.ndarray, fade_s: float = 0.010) -> np.ndarray:
    """Smoothly taper the last fade_s seconds to exact 0.0."""
    out = x.copy()
    k = min(len(out), int(round(fade_s * SR)))
    if k > 1:
        idx = np.arange(k, dtype=np.float64)
        out[-k:] *= 0.5 * (1.0 + np.cos(np.pi * idx / (k - 1)))
    elif k == 1:
        out[-1] = 0.0
    return out


def biquad_coeffs(kind: str, f0: float, q: float) -> tuple[float, float, float, float, float]:
    """RBJ Audio EQ Cookbook 2nd-order biquad coefficients normalized by a0."""
    f0 = max(10.0, min(f0, 0.49 * SR))
    w0 = 2.0 * math.pi * f0 / SR
    cos_w0 = math.cos(w0)
    sin_w0 = math.sin(w0)
    alpha = sin_w0 / (2.0 * q)

    if kind == "lpf":
        b0 = (1.0 - cos_w0) * 0.5
        b1 = 1.0 - cos_w0
        b2 = (1.0 - cos_w0) * 0.5
    elif kind == "hpf":
        b0 = (1.0 + cos_w0) * 0.5
        b1 = -(1.0 + cos_w0)
        b2 = (1.0 + cos_w0) * 0.5
    elif kind == "bpf":
        b0 = alpha
        b1 = 0.0
        b2 = -alpha
    else:
        raise ValueError(f"Unknown biquad kind: {kind}")

    a0 = 1.0 + alpha
    a1 = -2.0 * cos_w0
    a2 = 1.0 - alpha
    return b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0


def apply_biquad(x: np.ndarray, kind: str, f0: float, q: float) -> np.ndarray:
    """Direct Form II Transposed biquad filter."""
    b0, b1, b2, a1, a2 = biquad_coeffs(kind, f0, q)
    y = np.empty_like(x, dtype=np.float64)
    z1 = 0.0
    z2 = 0.0
    for i in range(len(x)):
        xi = float(x[i])
        yi = b0 * xi + z1
        z1 = b1 * xi - a1 * yi + z2
        z2 = b2 * xi - a2 * yi
        y[i] = yi
    return y


def add_room_air(mono: np.ndarray, wet: float) -> tuple[np.ndarray, np.ndarray]:
    """Keep direct hit centered and add subtle warm living-room early reflections."""
    tail_pad = int(round(0.030 * SR))
    n_out = len(mono) + tail_pad

    left = np.zeros(n_out, dtype=np.float64)
    right = np.zeros(n_out, dtype=np.float64)
    left[: len(mono)] = mono
    right[: len(mono)] = mono

    lp = apply_biquad(mono, "lpf", 2200.0, 0.707)

    def add_tap(buf: np.ndarray, delay_ms: float, scale: float) -> None:
        d = int(round(delay_ms * 0.001 * SR))
        end = min(n_out, d + len(lp))
        if end > d:
            buf[d:end] += scale * lp[: end - d]

    add_tap(left, 7.5, wet)
    add_tap(left, 16.2, 0.45 * wet)
    add_tap(right, 9.1, wet)
    add_tap(right, 19.4, 0.45 * wet)

    return fade_out_tail(left, 0.010), fade_out_tail(right, 0.010)


def synth_velvet_felt(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.110 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f_inst = 138.0 + 220.0 * np.exp(-t / 0.0045)
    phi = np.cumsum(2.0 * np.pi * f_inst / SR)
    layer_a = np.sin(phi) * attack_env(n, 0.0012) * np.exp(-t / 0.015) * 0.78
    layer_b = np.sin(2.0 * np.pi * 285.0 * t) * attack_env(n, 0.0015) * np.exp(-t / 0.018) * 0.26
    layer_c = apply_biquad(rng.standard_normal(n), "bpf", 1150.0, 1.3) * attack_env(n, 0.0006) * np.exp(-t / 0.0042) * 0.38
    mono = apply_biquad(apply_biquad(layer_a + layer_b + layer_c, "hpf", 45.0, 0.707), "lpf", 2600.0, 0.707)
    return add_room_air(fade_out_tail(mono, 0.010), 0.06)


def synth_projection_click(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.085 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    p1 = apply_biquad(rng.standard_normal(n), "bpf", 2150.0, 1.6) * attack_env(n, 0.0003) * np.exp(-t / 0.0022) * 0.65
    p2_raw = apply_biquad(rng.standard_normal(n), "bpf", 1350.0, 1.8) * attack_env(n, 0.0003) * np.exp(-t / 0.0032) * 0.35
    p2 = np.zeros(n, dtype=np.float64)
    delay = int(round(0.0017 * SR))
    p2[delay:] = p2_raw[: n - delay]
    att_b = attack_env(n, 0.0005)
    layer_b = att_b * (
        0.34 * np.sin(2.0 * np.pi * 640.0 * t) * np.exp(-t / 0.009)
        + 0.20 * np.sin(2.0 * np.pi * 1490.0 * t) * np.exp(-t / 0.0055)
        + 0.10 * np.sin(2.0 * np.pi * 2820.0 * t) * np.exp(-t / 0.0030)
    )
    layer_c = 0.24 * np.sin(2.0 * np.pi * 195.0 * t) * attack_env(n, 0.0006) * np.exp(-t / 0.008)
    mono = apply_biquad(apply_biquad(p1 + p2 + layer_b + layer_c, "hpf", 60.0, 0.707), "lpf", 4600.0, 0.75)
    return add_room_air(fade_out_tail(mono, 0.010), 0.05)


def synth_smoked_glass(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.150 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 349.23
    layer_a = (
        0.78 * np.sin(2.0 * np.pi * 1.00 * f0 * t) * attack_env(n, 0.0018) * np.exp(-t / 0.042)
        + 0.26 * np.sin(2.0 * np.pi * 2.00 * f0 * t) * attack_env(n, 0.0012) * np.exp(-t / 0.022)
        + 0.12 * np.sin(2.0 * np.pi * 2.76 * f0 * t) * attack_env(n, 0.0008) * np.exp(-t / 0.011)
        + 0.06 * np.sin(2.0 * np.pi * 4.08 * f0 * t) * attack_env(n, 0.0006) * np.exp(-t / 0.0055)
    )
    layer_b = apply_biquad(rng.standard_normal(n), "bpf", 1450.0, 1.8) * attack_env(n, 0.0006) * np.exp(-t / 0.0035) * 0.24
    layer_c = 0.16 * np.sin(2.0 * np.pi * 0.5 * f0 * t) * attack_env(n, 0.0025) * np.exp(-t / 0.028)
    mono = apply_biquad(apply_biquad(layer_a + layer_b + layer_c, "hpf", 50.0, 0.707), "lpf", 3800.0, 0.707)
    return add_room_air(fade_out_tail(mono, 0.010), 0.09)


def synth_warm_marimba(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.165 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 293.66
    layer_a = (
        0.85 * np.sin(2.0 * np.pi * 1.00 * f0 * t) * attack_env(n, 0.0022) * np.exp(-t / 0.052)
        + 0.12 * np.sin(2.0 * np.pi * 2.00 * f0 * t) * attack_env(n, 0.0020) * np.exp(-t / 0.024)
        + 0.28 * np.sin(2.0 * np.pi * 3.98 * f0 * t) * attack_env(n, 0.0008) * np.exp(-t / 0.013)
        + 0.06 * np.sin(2.0 * np.pi * 9.15 * f0 * t) * attack_env(n, 0.0005) * np.exp(-t / 0.0035)
    )
    f_mal = 210.0 + 270.0 * np.exp(-t / 0.004)
    phi_mal = np.cumsum(2.0 * np.pi * f_mal / SR)
    layer_b = (
        0.30 * np.sin(phi_mal) * attack_env(n, 0.0007) * np.exp(-t / 0.0075)
        + apply_biquad(rng.standard_normal(n), "bpf", 850.0, 1.2) * attack_env(n, 0.0006) * np.exp(-t / 0.004) * 0.16
    )
    mono = apply_biquad(apply_biquad(layer_a + layer_b, "hpf", 45.0, 0.707), "lpf", 3400.0, 0.707)
    return add_room_air(fade_out_tail(mono, 0.010), 0.08)


def synth_curtain_whisper(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.125 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f_inst = 108.0 + 115.0 * np.exp(-t / 0.008)
    phi = np.cumsum(2.0 * np.pi * f_inst / SR)
    layer_a = 0.82 * np.sin(phi) * attack_env(n, 0.0035) * np.exp(-t / 0.028)
    brush = apply_biquad(apply_biquad(rng.standard_normal(n), "bpf", 1250.0, 0.95), "lpf", 2600.0, 0.707)
    layer_b = brush * attack_env(n, 0.0045) * np.exp(-t / 0.016) * 0.24
    layer_c = 0.18 * np.sin(2.0 * np.pi * 246.94 * t) * attack_env(n, 0.0040) * np.exp(-t / 0.024)
    mono = apply_biquad(apply_biquad(layer_a + layer_b + layer_c, "hpf", 40.0, 0.707), "lpf", 2400.0, 0.707)
    return add_room_air(fade_out_tail(mono, 0.010), 0.07)


def synth_champagne_pluck(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.180 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 293.66  # Base D4; Android SoundPool pitch-steps gently through D4-F4-G4-A4
    f_inst = f0 * (1.0 + 0.012 * np.exp(-t / 0.006))
    phi = np.cumsum(2.0 * np.pi * f_inst / SR)
    layer_a = (
        0.78 * np.sin(1.0 * phi) * attack_env(n, 0.0018) * np.exp(-t / 0.062)
        + 0.30 * np.sin(2.0 * phi) * attack_env(n, 0.0012) * np.exp(-t / 0.030)
        + 0.11 * np.sin(3.0 * phi) * attack_env(n, 0.0009) * np.exp(-t / 0.015)
        + 0.045 * np.sin(4.0 * phi) * attack_env(n, 0.0006) * np.exp(-t / 0.007)
    )
    layer_b = apply_biquad(rng.standard_normal(n), "bpf", 1600.0, 1.5) * attack_env(n, 0.0007) * np.exp(-t / 0.0038) * 0.18
    mono = apply_biquad(apply_biquad(layer_a + layer_b, "hpf", 50.0, 0.707), "lpf", 3600.0, 0.707)
    return add_room_air(fade_out_tail(mono, 0.010), 0.10)


ASSETS = [
    ("nav_velvet_felt.wav", synth_velvet_felt, -5.5, 101),
    ("nav_projection_click.wav", synth_projection_click, -6.0, 202),
    ("nav_smoked_glass.wav", synth_smoked_glass, -7.5, 303),
    ("nav_warm_marimba.wav", synth_warm_marimba, -7.5, 404),
    ("nav_curtain_whisper.wav", synth_curtain_whisper, -5.5, 505),
    ("nav_champagne_pluck.wav", synth_champagne_pluck, -7.5, 606),
]


def write_stereo_wav(path: str, left: np.ndarray, right: np.ndarray) -> None:
    if not (np.all(np.isfinite(left)) and np.all(np.isfinite(right))):
        raise RuntimeError(f"Non-finite samples in {path}")
    interleaved = np.empty(len(left) * 2, dtype="<i2")
    interleaved[0::2] = np.round(np.clip(left, -1.0, 1.0) * 32767.0).astype("<i2")
    interleaved[1::2] = np.round(np.clip(right, -1.0, 1.0) * 32767.0).astype("<i2")
    with wave.open(path, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(SR)
        wf.writeframes(interleaved.tobytes())


def main() -> None:
    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out_dir = os.path.join(repo_root, "client-tv", "android", "app", "src", "main", "res", "raw")
    os.makedirs(out_dir, exist_ok=True)
    pre_roll = int(round(0.002 * SR))

    for filename, synth_fn, target_db, seed in ASSETS:
        rng = np.random.default_rng(seed)
        hl, hr = synth_fn(rng)
        peak = max(float(np.max(np.abs(hl))), float(np.max(np.abs(hr))))
        scale = (10.0 ** (target_db / 20.0)) / peak

        total_len = max(int(round(0.185 * SR)), pre_roll + len(hl))
        left = np.zeros(total_len, dtype=np.float64)
        right = np.zeros(total_len, dtype=np.float64)
        left[pre_roll : pre_roll + len(hl)] = hl * scale
        right[pre_roll : pre_roll + len(hr)] = hr * scale

        out_path = os.path.join(out_dir, filename)
        write_stereo_wav(out_path, left, right)
        peak_db = 20.0 * math.log10(max(float(np.max(np.abs(left))), float(np.max(np.abs(right)))))
        print(f"{filename:<28} {1000.0 * total_len / SR:5.0f} ms | peak={peak_db:6.2f} dBFS | {os.path.getsize(out_path):,} B")


if __name__ == "__main__":
    main()
