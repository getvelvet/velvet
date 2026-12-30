#!/usr/bin/env python3
"""Replay a NAS household session and account for every container byte.

    python3 scripts/bench-nas-memory.py target/before target/after
    python3 scripts/bench-nas-memory.py --cpus 2 --env MALLOC_ARENA_MAX=2 target/after

Requires FFmpeg, curl, systemd user scopes and cgroup v2. The four generated
MKVs (HEVC-sized bitrate, E-AC-3, 20 SRT tracks, real Cues) and an artwork wall
are reused from --fixtures (default target/nas-bench, about 9 GiB).

One JSON line per fresh server. Every step reports, in KiB:
    rss_anon, vm_rss   the brain alone (/proc/<pid>/status)
    peak_anon          highest rss_anon sampled every 20 ms during the step
    cg_anon, cg_file   the whole scope, FFmpeg children included (memory.stat)
    peak_cg_anon       highest cg_anon during the step
    cg_peak            highest cg_anon + cg_file during the step
The video files are dropped from the page cache before each launch, so the
pages a server reads are charged to its own cgroup, as on a real NAS.
"""

import argparse
import concurrent.futures
import hashlib
import importlib.util
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("bench_local_stream", HERE / "bench-local-stream.py")
stream = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(stream)
api, MIB = stream.api, stream.MIB
TITLES = ["Alpha", "Bravo", "Charlie", "Delta"]
SECONDS = 1200


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", *map(str, args)], check=True)


def fixtures(root, episodes):
    """Large MKVs, a sparse-file series inventory and full-size JPEG artwork."""
    movies, shows, art = root / "movies", root / "series", root / "artwork"
    if (root / "ready").exists():
        return
    # Never clear a directory this script did not make.
    if root.exists() and any(root.iterdir()):
        raise SystemExit(f"{root} is not empty and has no finished fixtures: delete it first")
    movies.mkdir(parents=True)
    segment, subs = root / "segment.mkv", root / "subs.srt"
    ffmpeg("-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=24", "-f", "lavfi", "-i",
           "anoisesrc=r=48000:a=0.2", "-t", 60, "-vf", "noise=alls=60:allf=t", "-c:v", "libx264",
           "-preset", "ultrafast", "-b:v", "14M", "-maxrate", "14M", "-bufsize", "14M", "-g", 48,
           "-c:a", "eac3", "-b:a", "384k", segment)

    def stamp(ms):
        return "%02d:%02d:%02d,%03d" % (ms // 3600000, ms // 60000 % 60, ms // 1000 % 60, ms % 1000)

    subs.write_text("".join(
        f"{i + 1}\n{stamp(i * 1500 + i % 7 * 90)} --> {stamp(i * 1500 + 1100)}\nLine number {i}\n\n"
        for i in range(SECONDS * 1000 // 1500 - 1)))
    langs = "eng fre ger spa ita por dut swe nor dan fin pol cze hun rum gre tur jpn kor chi".split()
    for title in TITLES:
        maps = ["-map", "0:v", "-map", "0:a"]
        for i, lang in enumerate(langs):
            maps += ["-map", "1:0", f"-metadata:s:s:{i}", f"language={lang}"]
        ffmpeg("-stream_loop", SECONDS // 60 - 1, "-i", segment, "-i", subs, *maps, "-c", "copy",
               "-c:s", "srt", "-t", SECONDS, movies / f"{title} (2025).mkv")
    ffmpeg("-i", segment, "-map", "0", "-c", "copy", "-t", 1, root / "episode.mkv")
    data = (root / "episode.mkv").read_bytes()[:300_000]
    for i in range(episodes):
        folder = shows / f"Show {i // 60}" / f"Season {i // 20 % 3 + 1:02d}"
        folder.mkdir(parents=True, exist_ok=True)
        path = folder / f"Show {i // 60} S{i // 20 % 3 + 1:02d}E{i % 20 + 1:02d}.mkv"
        with path.open("wb") as f:
            f.write(data)
            f.seek(200 * MIB)
            f.write(i.to_bytes(8, "little"))
    for variant, size, count in [("poster", "300x450", 160), ("landscape", "640x360", 60),
                                 ("backdrop", "1280x720", 40)]:
        (art / variant).mkdir(parents=True)
        for i in range(count):
            name = hashlib.sha256(f"{variant}{i}".encode()).hexdigest()
            ffmpeg("-f", "lavfi", "-i", f"mandelbrot=size={size}:start_scale={3 / (i + 1)}",
                   "-frames:v", 1, "-q:v", 3, "-f", "mjpeg", art / variant / f"{name}.webp")
    (root / "ready").touch()


def config(home, library):
    (home / "local.toml").write_text(f"""[brain]
enable_mdns=false
require_auth=false
update_check=false
[catalog]
warm_interval_mins=0
[scrapers]
builtin=false
[[local_libraries]]
name="Movies"
id="movies"
kind="movies"
path={json.dumps(str(library / "movies"))}
[[local_libraries]]
name="Series"
id="series"
kind="series"
path={json.dumps(str(library / "series"))}
""")


class Server:
    def __init__(self, home, binary, args):
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "RUST_LOG": "error",
               "VELVET_NO_MDNS": "1", "VELVET_NO_UPDATE_CHECK": "1",
               **dict(e.split("=", 1) for e in args.env)}
        limits = [f"--property=MemoryMax={args.memory_mib}M", "--property=MemorySwapMax=0"]
        pin = ["taskset", "-c", f"0-{args.cpus - 1}"] if args.cpus else []
        self.proc = subprocess.Popen(
            ["systemd-run", "--user", "--quiet", "--scope", *limits, "env", "-i",
             *(f"{k}={v}" for k, v in env.items()), *pin, str(binary.resolve()), "serve", "--json",
             "--config", "local.toml", "--bind", "127.0.0.1:0", "--data-dir", "data",
             "--plugins-dir", "plugins", "--no-web-remote"],
            cwd=home, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.address = json.loads(self.proc.stdout.readline())["bind"]
        group = Path(f"/proc/{self.proc.pid}/cgroup").read_text().strip().split("::")[-1]
        if not group.endswith(".scope"):
            raise RuntimeError("expected an isolated systemd user scope")
        self.scope = Path("/sys/fs/cgroup" + group)
        self.steps, self.live = [], True
        self.peak_anon = self.peak_cg_anon = self.peak_cg = 0
        self.ffmpeg = False
        self.sampler = threading.Thread(target=self.watch, daemon=True)
        self.sampler.start()

    def read(self):
        status = stream.snapshot(self.proc.pid)
        stat = dict(line.split() for line in (self.scope / "memory.stat").read_text().splitlines())
        return {"rss_anon": status["RssAnon"], "vm_rss": status["VmRSS"],
                "threads": status["Threads"], "cg_anon": int(stat["anon"]) // 1024,
                "cg_file": int(stat["file"]) // 1024}

    def watch(self):
        while self.live:
            try:
                now = self.read()
                self.ffmpeg |= len((self.scope / "cgroup.procs").read_text().split()) > 1
            except (OSError, KeyError):
                return
            self.peak_anon = max(self.peak_anon, now["rss_anon"])
            self.peak_cg_anon = max(self.peak_cg_anon, now["cg_anon"])
            self.peak_cg = max(self.peak_cg, now["cg_anon"] + now["cg_file"])
            time.sleep(0.02)

    def settle(self):
        time.sleep(0.6)
        for _ in range(100):
            before = stream.cpu(self.scope / "cpu.stat")["usage_usec"]
            time.sleep(0.1)
            if stream.cpu(self.scope / "cpu.stat")["usage_usec"] - before < 5000:
                return

    def step(self, name):
        time.sleep(0.2)
        cpu = stream.cpu(self.scope / "cpu.stat")["usage_usec"]
        self.steps.append({"step": name, **self.read(), "peak_anon": self.peak_anon,
                           "peak_cg_anon": self.peak_cg_anon, "cg_peak": self.peak_cg, "cpu_s": cpu / 1e6})
        self.peak_anon = self.peak_cg_anon = self.peak_cg = 0

    def close(self):
        self.live = False
        self.sampler.join()
        self.proc.terminate()
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            raise

    def get(self, path, byte_range=None):
        """Status, headers dropped. curl keeps the client's cost out of the scope."""
        cmd = ["curl", "-sS", "-o", "/dev/null", "-w", "%{http_code} %{size_download}"]
        if byte_range:
            cmd += ["-r", byte_range]
        out = subprocess.run(cmd + [f"http://{self.address}{path}"], check=True,
                             capture_output=True, text=True).stdout.split()
        return int(out[0]), int(out[1])


def browse(server, library, wall):
    """Home, two library walls and a full screenful of artwork at a time."""
    for path in ("home", "local/libraries"):
        api(server.address, "GET", path)
    after = ""
    while True:
        page = api(server.address, "GET", f"local/unmatched?limit=200&after={after}")
        after = page["next"]
        if not after:
            break
    paths = [f"/api/v1/artwork/{p.parent.name}/{p.name}?fmt=etc2"
             for p in sorted((library / "artwork").glob("*/*.webp"))][wall::2]
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        for status, size in pool.map(server.get, paths):
            if status != 200 or size < 1000:
                raise RuntimeError(f"artwork returned HTTP {status}")


def play(server, item, mib):
    """What the Android player asks for: head, tail, body, tracks and cues."""
    media = {"media_id": item["media_id"], "device_id": "bench-tv"}
    found = api(server.address, "POST", "streams/resolve", {
        **media, "ids": {}, "kind": "movie", "title": item["title"], "year": item["year"]})
    candidate = found["candidates"][0]
    started = api(server.address, "POST", "streams/play",
                  {**media, "info_hash": item["uid"], "candidate": candidate})
    url = urlsplit(started["direct_url"])
    path, size, pid = f"{url.path}?{url.query}", item["size_bytes"], started["playback_id"]
    if server.get(path, "0-2097151") != (206, 2 * MIB):
        raise RuntimeError("wrong head range")
    if server.get(path, f"{size - 4 * MIB}-{size - 1}") != (206, 4 * MIB):
        raise RuntimeError("wrong tail range")
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        length = min(mib * MIB, size)
        body = pool.submit(server.get, path, f"0-{length - 1}")
        tracks = api(server.address, "GET", f"streams/{pid}/tracks")
        subs = tracks["subtitles"]
        if len(subs) < 20:
            raise RuntimeError(f"expected 20 subtitle tracks, got {len(subs)}")
        for sub in subs[:2]:
            if server.get(sub["vtt_url"])[0] != 200:
                raise RuntimeError("subtitle track failed")
        # Polling the selected track starts the FFmpeg speech sampler. The
        # noise in the fixtures has no speech to match, so any result is fine.
        server.ffmpeg = False
        for _ in range(50):
            sync = api(server.address, "GET", f"subtitles/sync?id={subs[0]['sync_id']}")
            if sync["state"] != "pending":
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("the speech sampler did not finish")
        if not server.ffmpeg:
            raise RuntimeError("the speech sampler never ran FFmpeg")
        for i in range(10):
            api(server.address, "POST", "progress",
                {**media, "kind": "movie", "title": item["title"], "position_secs": 60.0 + i,
                 "duration_secs": 1200.0, "percent": 5.0, "watched": False, "playback_id": pid,
                 "last_played": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())})
        if body.result() != (206, length):
            raise RuntimeError("wrong body range")


def uncache(root):
    for path in [*(root / "movies").iterdir(), *(root / "series").rglob("*.mkv")]:
        with path.open("rb") as f:
            os.fdatasync(f.fileno())
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)


def session(root, binary, args):
    with tempfile.TemporaryDirectory(prefix="home-", dir=root) as temp:
        home = Path(temp)
        config(home, root)
        (home / "data").mkdir()
        shutil.copytree(root / "artwork", home / "data" / "artwork")
        if args.plugins:
            shutil.copytree(args.plugins, home / "plugins")
        # First launch: migrations, demo artwork and the first index.
        uncache(root)
        first = Server(home, binary, args)
        try:
            api(first.address, "POST", "local/rescan")
            wait_indexed(first)
            first.settle()
            first.step("first index")
        finally:
            first.close()
        uncache(root)
        server = Server(home, binary, args)
        server.steps = first.steps
        try:
            server.settle()
            api(server.address, "POST", "devices/register", {
                "device_id": "bench-tv", "name": "Bench", "model": "mdarcy", "max_width": 3840,
                "max_height": 2160, "supports_hevc": True, "supports_av1": False,
                "supports_dolby_vision": True, "supports_hdr10": True, "max_bitrate_mbps": 100,
                "audio_output": "hdmi_earc"})
            items = wait_indexed(server)
            server.step("idle")
            browse(server, root, 0)
            server.step("browse")
            for title in TITLES:
                play(server, items[title], args.mib)
                server.step(f"play {title[0]}")
            browse(server, root, 1)
            server.step("browse again")
            time.sleep(args.rest)
            server.step(f"rest {args.rest}s")
            print(json.dumps({"name": str(binary), "env": args.env, "cpus": args.cpus,
                              "steps": server.steps}), flush=True)
            return server.steps
        finally:
            server.close()


def wait_indexed(server):
    for _ in range(600):
        movies = api(server.address, "GET", "local/unmatched?limit=200&library_id=movies")["items"]
        series = api(server.address, "GET", "local/unmatched?limit=1&library_id=series")["items"]
        if len(movies) == len(TITLES) and series:
            return {item["filename"].split()[0]: item for item in movies}
        time.sleep(0.2)
    raise RuntimeError("library was not indexed")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binaries", type=Path, nargs="+")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--mib", type=int, default=1024, help="streamed per file")
    parser.add_argument("--cpus", type=int, default=0, help="pin to N CPUs (a DS218+ has 2)")
    parser.add_argument("--memory-mib", type=int, default=1024, help="container limit")
    parser.add_argument("--episodes", type=int, default=2456)
    parser.add_argument("--rest", type=int, default=5, help="idle seconds before the last sample")
    parser.add_argument("--env", action="append", default=[], metavar="K=V")
    parser.add_argument("--plugins", type=Path, help="directory of .component.wasm files to load")
    parser.add_argument("--fixtures", type=Path, default=Path("target/nas-bench"))
    args = parser.parse_args()
    root = args.fixtures.resolve()
    fixtures(root, args.episodes)
    results = {str(b): [] for b in args.binaries}
    for _ in range(args.runs):
        for binary in args.binaries:
            results[str(binary)].append(session(root, binary, args))
    for name, runs in results.items():
        print(f"\n{name}: median MiB of {len(runs)}", file=sys.stderr)
        print(f"{'step':14}" + "".join(f"{k:>14}" for k in COLUMNS), file=sys.stderr)
        for steps in zip(*runs):
            cells = [statistics.median(s[k] for s in steps) for k in COLUMNS]
            print(f"{steps[0]['step']:14}" + "".join(
                f"{v / 1024:14.1f}" if k != "cpu_s" else f"{v:14.2f}"
                for k, v in zip(COLUMNS, cells)), file=sys.stderr)


COLUMNS = ("rss_anon", "peak_anon", "vm_rss", "cg_anon", "peak_cg_anon", "cg_file", "cg_peak",
           "cpu_s")

if __name__ == "__main__":
    main()
