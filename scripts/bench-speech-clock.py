#!/usr/bin/env python3
"""CPU cost and accuracy of Speech-Clock, end to end, for one or more `velvet-brain` builds (Linux).

    cargo build --release -p velvet-brain
    python3 scripts/bench-speech-clock.py --media DIR \
        --brain before=/path/to/old/velvet-brain --brain after=target/release/velvet-brain

`--media` keeps the generated films between runs (about 6 GB): 45 minutes of 4K HEVC at 17 Mb/s
with an SRT track inside the MKV, over E-AC-3 5.1, TrueHD 5.1, or TrueHD beside its AC-3 twin.
The centre channel carries speech-like syllables, the others a score. The subtitle is in place
(`synced`), 2.5 s late (`late`) or timed for 25 fps (`pal`). `--audio 5.1.flac --srt lines.srt`
builds the same films around a real mix instead (repeated to length).

Each case is one real play over HTTP: resolve the local file, start it, take the inventory's
lease and poll it like a TV until it is decided. Then the brain restarts on the same data
directory and the play is repeated. Reported per play, all from `/proc`:

* `brain` / `ffmpeg`: core-seconds of the brain itself and of its reaped children, from the
  start of the play to the decision
* `first 10 s`: the part of both spent in the first ten seconds
* `spawns`: FFmpeg processes started, `decided`: seconds until the verdict, and the verdict

`--cpus 12,13` pins everything (two efficiency cores are the closest a laptop gets to a NAS).
"""

from __future__ import annotations

import argparse
import array
import json
import math
import os
import random
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

MINUTES = 45
TICK = os.sysconf("SC_CLK_TCK")
SUBS = {"synced": (1.0, 0.0), "late": (1.0, 2.5), "pal": (23.976 / 25, 0.0)}
AUDIO = ("eac3", "truehd", "truehd+ac3")


def ffmpeg(*args: object) -> None:
    subprocess.run(
        ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y", *map(str, args)],
        check=True,
    )


def speech(path: Path) -> list[tuple[float, float]]:
    """Eight kHz of voiced syllables in lines of irregular length. Returns the subtitles."""
    rng = random.Random(7)
    rate = 8000
    syllables = []
    for pitch in range(100, 240, 7):
        n = rng.randrange(1000, 1900)
        wave = array.array("h")
        for i in range(n):
            t = i / rate
            tone = sum(math.sin(2 * math.pi * pitch * k * t) / k for k in range(1, 12))
            wave.append(int(5200 * tone * math.sin(math.pi * i / n) ** 0.5))
        syllables.append(wave.tobytes())
    out, at, lines = bytearray(), 0.0, []
    while at < MINUTES * 60 - 12:
        pause = rng.choice((0.5, 0.8, 1.3, 2.2, 3.5, 6.0)) * rng.uniform(0.8, 1.3)
        if rng.random() < 0.03:
            pause += rng.uniform(10, 40)
        out += bytes(2 * int(pause * rate))
        begin = len(out) / 2 / rate
        for _ in range(rng.randrange(4, 17)):
            out += rng.choice(syllables) + bytes(2 * rng.randrange(0, 500))
        at = len(out) / 2 / rate
        # Shown a touch early, and left up a little longer than it is spoken.
        lines.append((max(0.0, begin - 0.06), at + rng.uniform(0.1, 0.35)))
    out += bytes(2 * rate * MINUTES * 60 - len(out))
    path.write_bytes(out)
    return lines


def read_srt(path: Path) -> list[tuple[float, float]]:
    def seconds(text: str) -> float:
        h, m, s = text.strip().split()[0].replace(",", ".").split(":")
        return int(h) * 3600 + int(m) * 60 + float(s)

    rows = path.read_text(encoding="utf-8", errors="replace").splitlines()
    return [tuple(map(seconds, r.split("-->"))) for r in rows if "-->" in r]  # type: ignore[misc]


def write_srt(path: Path, lines: list[tuple[float, float]], ratio: float, offset: float) -> None:
    def stamp(t: float) -> str:
        ms = round((t * ratio + offset) * 1000)
        return f"{ms // 3600000:02}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02},{ms % 1000:03}"

    path.write_text(
        "".join(f"{i}\n{stamp(a)} --> {stamp(b)}\nLine {i}\n\n" for i, (a, b) in enumerate(lines, 1))
    )


def films(media: Path, audio: Path | None, srt: Path | None) -> dict[str, Path]:
    """The films by case, made where they are missing."""
    kind = "real" if audio else "made"
    media.mkdir(parents=True, exist_ok=True)
    video, mix, cues = media / "video.mkv", media / f"{kind}.flac", media / f"{kind}.json"
    if not video.exists():
        print("making the video", file=sys.stderr)
        ffmpeg("-f", "lavfi", "-i", "testsrc2=size=3840x2160:rate=24000/1001,noise=alls=22:allf=t",
               "-t", 12, "-pix_fmt", "yuv420p10le", "-c:v", "libx265", "-preset", "ultrafast",
               "-x265-params", "keyint=48:bitrate=17000:vbv-maxrate=26000:vbv-bufsize=26000:log-level=none",
               media / "loop.tmp.mkv")
        os.replace(media / "loop.tmp.mkv", video)
    if not cues.exists():
        print("making the sound", file=sys.stderr)
        if audio and srt:
            probe = subprocess.run(
                ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", audio],
                check=True, capture_output=True, text=True)
            length = float(probe.stdout)
            once = read_srt(srt)
            lines = [(a + i * length, b + i * length) for i in range(math.ceil(MINUTES * 60 / length))
                     for a, b in once if b + i * length < MINUTES * 60]
            ffmpeg("-stream_loop", -1, "-i", audio, "-t", MINUTES * 60, "-c:a", "flac", mix)
        else:
            raw = media / "voice.raw"
            lines = speech(raw)
            ffmpeg("-f", "s16le", "-ar", 8000, "-ac", 1, "-i", raw,
                   "-f", "lavfi", "-i", "anoisesrc=color=pink:amplitude=0.05:sample_rate=48000",
                   "-f", "lavfi", "-i", "sine=frequency=220:sample_rate=48000,tremolo=f=0.3:d=0.8,volume=0.4",
                   "-filter_complex",
                   "[0:a]aresample=48000[v];[1:a]volume=0.03[hiss];[v][hiss]amix=inputs=2:normalize=0[c];"
                   "[2:a]asplit=4[l][r][ls][rs];[1:a]lowpass=f=90[lfe];"
                   "[l][r][c][lfe][ls][rs]join=inputs=6:channel_layout=5.1:map=0.0-FL|1.0-FR|2.0-FC|3.0-LFE|4.0-BL|5.0-BR[a]",
                   "-map", "[a]", "-t", MINUTES * 60, "-c:a", "flac", mix)
            raw.unlink()
        cues.write_text(json.dumps(lines))
    lines = json.loads(cues.read_text())
    encoders = {
        "eac3": ["-map", "1:a", "-c:a", "eac3", "-b:a", "768k"],
        "truehd": ["-map", "1:a", "-c:a", "truehd", "-strict", "-2"],
        "truehd+ac3": ["-map", "1:a", "-map", "1:a", "-c:a:0", "truehd", "-c:a:1", "ac3",
                       "-b:a:1", "640k", "-strict", "-2"],
    }
    out = {}
    for codec in AUDIO:
        for sub, (ratio, offset) in SUBS.items():
            if codec != "eac3" and sub == "pal":
                continue
            film = media / kind / f"{kind} {codec.replace('+', ' with ')} {sub}.mkv"
            film.parent.mkdir(exist_ok=True)
            out[f"{codec} {sub}"] = film
            if film.exists():
                continue
            print(f"making {film.name}", file=sys.stderr)
            text, tmp = media / "lines.srt", media / "film.tmp.mkv"
            write_srt(text, lines, ratio, offset)
            ffmpeg("-stream_loop", -1, "-i", video, "-i", mix, "-i", text, "-map", "0:v",
                   *encoders[codec], "-map", "2:s", "-c:v", "copy", "-c:s", "srt", "-t", MINUTES * 60,
                   "-metadata:s:a", "language=eng", "-metadata:s:s", "language=eng", tmp)
            os.replace(tmp, film)
    return out


class Brain:
    def __init__(self, binary: Path, root: Path, library: Path):
        self.root = root
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.base = f"http://127.0.0.1:{s.getsockname()[1]}"
        for name in ("data", "plugins"):
            (root / name).mkdir(exist_ok=True)
        config = root / "velvet.toml"
        config.write_text(
            f'[brain]\nbind_addr = "{self.base[7:]}"\ndata_dir = "{root}/data"\n'
            f'plugins_dir = "{root}/plugins"\nenable_web_remote = false\nupdate_check = false\n'
            "[catalog]\nwarm_interval_mins = 0\nprewarm_artwork = false\n[segments]\nonline = false\n"
            f'[secrets]\npath = "{root}/secrets.toml"\n'
            f'[[local_libraries]]\nid = "bench"\nname = "Bench"\npath = "{library}"\nkind = "movies"\n'
        )
        # Counts what is started, and is then replaced by it.
        self.log, wrapper = root / "spawns", root / "ffmpeg"
        self.log.touch()
        wrapper.write_text(f'#!/bin/sh\ncase "$*" in *s16le*) echo 1 >> "{self.log}";; esac\n'
                           f'exec "{shutil.which("ffmpeg")}" "$@"\n')
        wrapper.chmod(0o755)
        self.child = subprocess.Popen(
            [binary, "--config", config], stdout=subprocess.DEVNULL, stderr=(root / "log").open("a"),
            env={**os.environ, "VELVET_FFMPEG": str(wrapper), "VELVET_NO_MDNS": "1",
                 "RUST_LOG": "warn"})
        for _ in range(300):
            try:
                self.call("/health")
                return
            except (OSError, urllib.error.URLError):
                time.sleep(0.1)
        raise SystemExit(f"the brain did not start; see {root}/log")

    def call(self, path: str, body: object = None) -> dict:
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.base + path, data, {"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=30) as reply:
            raw = reply.read()
        try:
            return json.loads(raw)
        except ValueError:
            return {}

    def cpu(self) -> tuple[float, float]:
        """Core-seconds of the brain, and of the children it has reaped."""
        stat = Path(f"/proc/{self.child.pid}/stat").read_text().rsplit(")", 1)[1].split()
        own, reaped = int(stat[11]) + int(stat[12]), int(stat[13]) + int(stat[14])
        return own / TICK, reaped / TICK

    def spawns(self) -> int:
        return len(self.log.read_text().splitlines())

    def settle(self) -> None:
        """Wait out scans and start-up work, so that none of it is counted."""
        last, quiet = sum(self.cpu()), 0
        while quiet < 4:
            time.sleep(0.5)
            now = sum(self.cpu())
            quiet, last = quiet + 1 if now - last <= 0.01 else 0, now

    def stop(self) -> None:
        self.child.send_signal(signal.SIGTERM)
        self.child.wait(30)


def play(brain: Brain, name: str) -> dict:
    items = brain.call("/api/v1/local/unmatched")["items"]
    item = next(i for i in items if i["filename"] == name)
    brain.settle()
    (own, children), spawns, began = brain.cpu(), brain.spawns(), time.monotonic()
    started = brain.call("/api/v1/streams/play", {"media_id": item["media_id"], "info_hash": item["uid"]})
    tracks = brain.call(f"/api/v1/streams/{started['playback_id']}/tracks?audio_index=0")
    lease = next(t["sync_id"] for t in tracks["subtitles"] if t.get("sync_id"))
    early = None
    status = {"state": "pending"}
    while status["state"] == "pending" and time.monotonic() - began < 120:
        time.sleep(1)
        if early is None and time.monotonic() - began >= 10:
            early = sum(brain.cpu()) - own - children
        status = brain.call(f"/api/v1/subtitles/sync?id={lease}")
    decided = time.monotonic() - began
    brain.settle()
    after = brain.cpu()
    total = (after[0] - own, after[1] - children)
    return {
        "brain": total[0], "ffmpeg": total[1], "total": sum(total),
        "early": sum(total) if early is None else early,
        "spawns": brain.spawns() - spawns, "decided": decided, "state": status["state"],
        "offset": status.get("offset_ms"), "ppm": status.get("ratio_ppm"),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--media", type=Path, required=True)
    parser.add_argument("--brain", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--audio", type=Path)
    parser.add_argument("--srt", type=Path)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--cases", default="", help="only cases containing this")
    parser.add_argument("--cpus", help="comma-separated CPUs to stay on")
    args = parser.parse_args()
    if bool(args.audio) != bool(args.srt):
        parser.error("--audio and --srt go together")
    cases = films(args.media.resolve(), args.audio, args.srt)
    if args.cpus:
        os.sched_setaffinity(0, {int(c) for c in args.cpus.split(",")})
    print("| case | build | play | brain | ffmpeg | total core-s | first 10 s | spawns | decided | verdict |")
    print("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |")
    for case, film in cases.items():
        if args.cases not in case:
            continue
        for spec in args.brain:
            build, _, binary = spec.partition("=")
            rows: dict[str, list[dict]] = {"cold": [], "after restart": []}
            for _ in range(args.runs):
                with tempfile.TemporaryDirectory(prefix="velvet-speech-") as tmp:
                    for when, results in rows.items():
                        brain = Brain(Path(binary).resolve(), Path(tmp), film.parent)
                        try:
                            results.append(play(brain, film.name))
                        finally:
                            brain.stop()
            for when, results in rows.items():
                mid = {k: statistics.median(r[k] for r in results)
                       for k in ("brain", "ffmpeg", "total", "early", "spawns", "decided")}
                said = {(r["state"], r["offset"], r["ppm"]) for r in results}
                verdict = "; ".join(
                    state + (f" {offset} ms, {ppm} ppm" if state == "timed" else "")
                    for state, offset, ppm in sorted(said, key=str))
                print(f"| {case} | {build} | {when} | {mid['brain']:.2f} | {mid['ffmpeg']:.2f} | "
                      f"{mid['total']:.2f} | {mid['early']:.2f} | {mid['spawns']:.0f} | "
                      f"{mid['decided']:.1f} s | {verdict} |", flush=True)


if __name__ == "__main__":
    main()
