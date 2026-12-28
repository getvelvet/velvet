#!/usr/bin/env python3
"""Generate Velvet v3 (Nap × Oxblood) living-room tile navigation sound assets.

Writes 10 soft, tactile 48 kHz 16-bit stereo PCM WAV masters to BOTH:
    client-tv/android/app/src/main/res/raw/nav_<name>.wav
    client-tv/web-shell/audio/nav_<name>.wav

Design rules (Velvet v3 — 2AM OLED living-room acoustics):
  - No kick-drum pitch drops or sub-millisecond impulse spikes.
  - Raised-cosine attacks (1.6-7.5 ms) so transients feel brushed, cushioned, or felt-damped.
  - High-pass >= 100 Hz to prevent TV speaker / soundbar subwoofer boominess.
  - Smooth low-pass <= 2900 Hz to eliminate metallic/brittle high-mid edge.
  - Mastered at -11.0 to -13.0 dBFS with subtle stereo room air so cues sit gently
    beneath cinema dialogue (-24 LKFS) rather than barking on every D-pad tap.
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


def fade_out_tail(x: np.ndarray, fade_s: float = 0.014) -> np.ndarray:
    """Smoothly taper the last fade_s seconds to exact 0.0."""
    out = x.copy()
    k = min(len(out), int(round(fade_s * SR)))
    if k > 1:
        idx = np.arange(k, dtype=np.float64)
        out[-k:] *= 0.5 * (1.0 + np.cos(np.pi * idx / (k - 1)))
    elif k == 1:
        out[-1] = 0.0
    return out


def soft_round(x: np.ndarray, drive: float = 1.15) -> np.ndarray:
    """Gentle analog warmth that rounds transient crests without audible distortion."""
    peak = float(np.max(np.abs(x)))
    if peak < 1e-9:
        return x
    norm = x / peak
    return np.tanh(norm * drive) / math.tanh(drive) * peak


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
    """Keep direct hit centered and wrap it in soft diffused living-room early reflections."""
    tail_pad = int(round(0.042 * SR))
    n_out = len(mono) + tail_pad

    left = np.zeros(n_out, dtype=np.float64)
    right = np.zeros(n_out, dtype=np.float64)
    left[: len(mono)] = mono
    right[: len(mono)] = mono

    lp = apply_biquad(mono, "lpf", 1900.0, 0.707)

    def add_tap(buf: np.ndarray, delay_ms: float, scale: float) -> None:
        d = int(round(delay_ms * 0.001 * SR))
        end = min(n_out, d + len(lp))
        if end > d:
            buf[d:end] += scale * lp[: end - d]

    add_tap(left, 10.8, wet)
    add_tap(left, 21.4, 0.48 * wet)
    add_tap(left, 33.0, 0.22 * wet)
    add_tap(right, 13.2, wet)
    add_tap(right, 25.1, 0.48 * wet)
    add_tap(right, 36.8, 0.22 * wet)

    return fade_out_tail(left, 0.014), fade_out_tail(right, 0.014)


# 1. Velvet Felt (default) — plush brushed-felt upholstery detent
def synth_velvet_felt(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.125 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    # Warm damped body without any kick-drum pitch drop
    body = (
        0.72 * np.sin(2.0 * np.pi * 235.0 * t + 0.18) * attack_env(n, 0.0045) * np.exp(-t / 0.022)
        + 0.28 * np.sin(2.0 * np.pi * 470.0 * t + 0.65) * attack_env(n, 0.0052) * np.exp(-t / 0.014)
    )
    # Soft brushed-nap air texture
    nap = (
        apply_biquad(rng.standard_normal(n), "bpf", 900.0, 0.85)
        * attack_env(n, 0.0038)
        * np.exp(-t / 0.010)
        * 0.34
    )
    mono = soft_round(apply_biquad(apply_biquad(body + nap, "hpf", 110.0, 0.707), "lpf", 1950.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.014), 0.14)


# 2. Projection Click — gentle damped analog cinema latch
def synth_projection_click(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.095 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    p1 = (
        apply_biquad(rng.standard_normal(n), "bpf", 1450.0, 1.3)
        * attack_env(n, 0.0016)
        * np.exp(-t / 0.0042)
        * 0.52
    )
    p2_raw = (
        apply_biquad(rng.standard_normal(n), "bpf", 920.0, 1.4)
        * attack_env(n, 0.0018)
        * np.exp(-t / 0.0055)
        * 0.34
    )
    p2 = np.zeros(n, dtype=np.float64)
    delay = int(round(0.0021 * SR))
    p2[delay:] = p2_raw[: n - delay]
    housing = (
        0.36 * np.sin(2.0 * np.pi * 520.0 * t + 0.25) * attack_env(n, 0.0020) * np.exp(-t / 0.011)
        + 0.16 * np.sin(2.0 * np.pi * 1040.0 * t + 0.80) * attack_env(n, 0.0018) * np.exp(-t / 0.0065)
    )
    mono = soft_round(apply_biquad(apply_biquad(p1 + p2 + housing, "hpf", 120.0, 0.707), "lpf", 2900.0, 0.70))
    return add_room_air(fade_out_tail(mono, 0.012), 0.10)


# 3. Smoked Glass — rounded dark glass harmonic shimmer
def synth_smoked_glass(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.165 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 349.23  # F4
    bell = (
        0.78 * np.sin(2.0 * np.pi * 1.00 * f0 * t + 0.10) * attack_env(n, 0.0045) * np.exp(-t / 0.048)
        + 0.24 * np.sin(2.0 * np.pi * 2.00 * f0 * t + 0.55) * attack_env(n, 0.0038) * np.exp(-t / 0.025)
        + 0.11 * np.sin(2.0 * np.pi * 1.50 * f0 * t + 1.10) * attack_env(n, 0.0050) * np.exp(-t / 0.032)
        + 0.06 * np.sin(2.0 * np.pi * 2.76 * f0 * t + 0.35) * attack_env(n, 0.0030) * np.exp(-t / 0.013)
    )
    breath = (
        apply_biquad(rng.standard_normal(n), "bpf", 1100.0, 1.4)
        * attack_env(n, 0.0028)
        * np.exp(-t / 0.006)
        * 0.14
    )
    mono = soft_round(apply_biquad(apply_biquad(bell + breath, "hpf", 110.0, 0.707), "lpf", 2700.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.014), 0.16)


# 4. Warm Marimba — cozy rosewood bar kissed with a soft yarn mallet
def synth_warm_marimba(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.175 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 293.66  # D4
    bar = (
        0.86 * np.sin(2.0 * np.pi * 1.00 * f0 * t + 0.12) * attack_env(n, 0.0048) * np.exp(-t / 0.054)
        + 0.14 * np.sin(2.0 * np.pi * 2.00 * f0 * t + 0.70) * attack_env(n, 0.0045) * np.exp(-t / 0.024)
        + 0.13 * np.sin(2.0 * np.pi * 3.98 * f0 * t + 1.25) * attack_env(n, 0.0032) * np.exp(-t / 0.014)
    )
    yarn = (
        apply_biquad(rng.standard_normal(n), "bpf", 660.0, 0.9)
        * attack_env(n, 0.0030)
        * np.exp(-t / 0.0075)
        * 0.18
    )
    mono = soft_round(apply_biquad(apply_biquad(bar + yarn, "hpf", 100.0, 0.707), "lpf", 2350.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.014), 0.14)


# 5. Linen Brush (rebranded from Curtain Whisper) — airy swept-nap fabric whisper
def synth_linen_brush(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.145 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    noise = rng.standard_normal(n)
    sweep_lo = apply_biquad(noise, "bpf", 780.0, 0.80) * attack_env(n, 0.0075) * np.exp(-t / 0.024) * 0.56
    sweep_hi = apply_biquad(noise, "bpf", 1480.0, 0.90) * attack_env(n, 0.0085) * np.exp(-t / 0.018) * 0.28
    hum = 0.24 * np.sin(2.0 * np.pi * 246.94 * t + 0.20) * attack_env(n, 0.0065) * np.exp(-t / 0.026)
    mono = soft_round(apply_biquad(apply_biquad(sweep_lo + sweep_hi + hum, "hpf", 120.0, 0.707), "lpf", 2150.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.014), 0.15)


# 6. Oxblood Kalimba (rebranded from Champagne Pluck) — felt-damped thumb piano
def synth_oxblood_kalimba(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.185 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 293.66  # D4; steps gently across D4-F4-G4-A4-G4-F4 pentatonic contour
    f_inst = f0 * (1.0 + 0.005 * np.exp(-t / 0.008))
    phi = np.cumsum(2.0 * np.pi * f_inst / SR)
    tine = (
        0.82 * np.sin(1.0 * phi + 0.10) * attack_env(n, 0.0038) * np.exp(-t / 0.062)
        + 0.22 * np.sin(2.0 * phi + 0.60) * attack_env(n, 0.0034) * np.exp(-t / 0.028)
        + 0.07 * np.sin(3.0 * phi + 1.15) * attack_env(n, 0.0028) * np.exp(-t / 0.014)
    )
    thumb = (
        apply_biquad(rng.standard_normal(n), "bpf", 1150.0, 1.2)
        * attack_env(n, 0.0025)
        * np.exp(-t / 0.0055)
        * 0.14
    )
    mono = soft_round(apply_biquad(apply_biquad(tine + thumb, "hpf", 110.0, 0.707), "lpf", 2550.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.014), 0.16)


# 7. Suede Tap (NEW) — ultra-quiet leather-and-suede fingertip rest
def synth_suede_tap(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.115 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    cushion = (
        0.74 * np.sin(2.0 * np.pi * 196.0 * t + 0.22) * attack_env(n, 0.0055) * np.exp(-t / 0.017)
        + 0.22 * np.sin(2.0 * np.pi * 392.0 * t + 0.75) * attack_env(n, 0.0060) * np.exp(-t / 0.011)
    )
    suede = (
        apply_biquad(rng.standard_normal(n), "bpf", 620.0, 0.80)
        * attack_env(n, 0.0042)
        * np.exp(-t / 0.009)
        * 0.30
    )
    mono = soft_round(apply_biquad(apply_biquad(cushion + suede, "hpf", 105.0, 0.707), "lpf", 1650.0, 0.66))
    return add_room_air(fade_out_tail(mono, 0.014), 0.12)


# 8. Walnut Detent (NEW) — refined oiled hardwood hi-fi rotary notch
def synth_walnut_detent(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.105 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    wood = (
        0.58 * np.sin(2.0 * np.pi * 392.0 * t + 0.15) * attack_env(n, 0.0026) * np.exp(-t / 0.012)
        + 0.34 * np.sin(2.0 * np.pi * 622.25 * t + 0.72) * attack_env(n, 0.0024) * np.exp(-t / 0.009)
        + 0.12 * np.sin(2.0 * np.pi * 960.0 * t + 1.30) * attack_env(n, 0.0022) * np.exp(-t / 0.006)
    )
    notch = (
        apply_biquad(rng.standard_normal(n), "bpf", 1180.0, 1.35)
        * attack_env(n, 0.0020)
        * np.exp(-t / 0.0048)
        * 0.24
    )
    mono = soft_round(apply_biquad(apply_biquad(wood + notch, "hpf", 120.0, 0.707), "lpf", 2350.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.012), 0.11)


# 9. Felt Piano (NEW) — intimate felt-rail upright note
def synth_felt_piano(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.195 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 261.63  # C4; steps gently across C4-D4-E4-G4-E4-D4 pentatonic contour
    strings = (
        0.84 * np.sin(2.0 * np.pi * 1.00 * f0 * t + 0.08) * attack_env(n, 0.0060) * np.exp(-t / 0.072)
        + 0.20 * np.sin(2.0 * np.pi * 2.00 * f0 * t + 0.45) * attack_env(n, 0.0055) * np.exp(-t / 0.036)
        + 0.08 * np.sin(2.0 * np.pi * 3.00 * f0 * t + 0.95) * attack_env(n, 0.0050) * np.exp(-t / 0.018)
    )
    felt_hammer = (
        apply_biquad(rng.standard_normal(n), "bpf", 700.0, 0.85)
        * attack_env(n, 0.0050)
        * np.exp(-t / 0.011)
        * 0.22
    )
    mono = soft_round(apply_biquad(apply_biquad(strings + felt_hammer, "hpf", 100.0, 0.707), "lpf", 2100.0, 0.66))
    return add_room_air(fade_out_tail(mono, 0.016), 0.18)


# 10. Amber Chime (NEW) — delicate muted celesta dusk shimmer
def synth_amber_chime(rng: np.random.Generator) -> tuple[np.ndarray, np.ndarray]:
    n = int(round(0.195 * SR))
    t = np.arange(n, dtype=np.float64) / SR
    f0 = 329.63  # E4; steps gently across E4-G4-A4-B4-A4-G4 pentatonic contour
    celesta = (
        0.82 * np.sin(2.0 * np.pi * 1.00 * f0 * t + 0.12) * attack_env(n, 0.0055) * np.exp(-t / 0.068)
        + 0.24 * np.sin(2.0 * np.pi * 2.00 * f0 * t + 0.65) * attack_env(n, 0.0048) * np.exp(-t / 0.034)
        + 0.055 * np.sin(2.0 * np.pi * 3.00 * f0 * t + 1.20) * attack_env(n, 0.0042) * np.exp(-t / 0.017)
    )
    shimmer = (
        apply_biquad(rng.standard_normal(n), "bpf", 1350.0, 1.3)
        * attack_env(n, 0.0045)
        * np.exp(-t / 0.008)
        * 0.09
    )
    mono = soft_round(apply_biquad(apply_biquad(celesta + shimmer, "hpf", 120.0, 0.707), "lpf", 2850.0, 0.68))
    return add_room_air(fade_out_tail(mono, 0.016), 0.20)


ASSETS = [
    ("nav_velvet_felt.wav", synth_velvet_felt, -11.0, 101),
    ("nav_projection_click.wav", synth_projection_click, -11.5, 202),
    ("nav_smoked_glass.wav", synth_smoked_glass, -12.5, 303),
    ("nav_warm_marimba.wav", synth_warm_marimba, -12.5, 404),
    ("nav_linen_brush.wav", synth_linen_brush, -11.5, 505),
    ("nav_oxblood_kalimba.wav", synth_oxblood_kalimba, -12.5, 606),
    ("nav_suede_tap.wav", synth_suede_tap, -11.5, 707),
    ("nav_walnut_detent.wav", synth_walnut_detent, -11.5, 808),
    ("nav_felt_piano.wav", synth_felt_piano, -13.0, 909),
    ("nav_amber_chime.wav", synth_amber_chime, -13.0, 1010),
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
    out_dirs = [
        os.path.join(repo_root, "client-tv", "android", "app", "src", "main", "res", "raw"),
        os.path.join(repo_root, "client-tv", "web-shell", "audio"),
    ]
    for d in out_dirs:
        os.makedirs(d, exist_ok=True)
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

        for out_dir in out_dirs:
            write_stereo_wav(os.path.join(out_dir, filename), left, right)
        peak_db = 20.0 * math.log10(max(float(np.max(np.abs(left))), float(np.max(np.abs(right)))))
        size_b = os.path.getsize(os.path.join(out_dirs[0], filename))
        print(f"{filename:<28} {1000.0 * total_len / SR:5.0f} ms | peak={peak_db:6.2f} dBFS | {size_b:,} B")


if __name__ == "__main__":
    main()
