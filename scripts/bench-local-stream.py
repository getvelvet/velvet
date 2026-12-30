#!/usr/bin/env python3
"""Compare Linux release brains on identical synthetic local HTTP ranges.

    python3 scripts/bench-local-stream.py --sendfile target/before target/after
    python3 scripts/bench-local-stream.py --files 1 --mib 64 --mbps 80 target/before target/after
    python3 scripts/bench-local-stream.py --cold --runs 1 target/before target/after

Requires FFmpeg, systemd user scopes and cgroup v2. Default workload uses
just over 8 GiB of temporary disk space. JSON lines contain one fresh process
per sample. CPU excludes setup and the client. Memory includes the whole server.
The optional sendfile reference omits Velvet's revision and access checks.
cpu = cgroup CPU seconds per decimal GB. mem = /proc snapshots before GET,
after each range, then after 200 ms idle (sizes in KiB except read_bytes).
client = client CPU seconds per wall second.
cg_* = cgroup memory.stat in KiB, at the same points as mem. cg_file_peak is the
highest page cache sampled during the run. Only --cold makes it meaningful: a
page belongs to the cgroup that first read it, and a warm cache is the client's.
"""

import argparse
import http.client
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

BLOCK = 256 * 1024
MIB = 1024 * 1024


def fixtures(library, count, length):
    library.mkdir()
    header = subprocess.check_output([
        "ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "testsrc2=size=320x180:rate=24", "-t", "2", "-c:v", "libx264",
        "-preset", "ultrafast", "-threads", "2", "-an", "-f", "matroska", "-",
    ])
    if len(header) > BLOCK:
        raise RuntimeError("MKV header exceeds the reserved block")
    templates = []
    for i in range(count):
        template = bytearray(os.urandom(BLOCK))
        templates.append(template)
        with (library / f"Feature {i} (2025).mkv").open("wb") as f:
            f.write(header.ljust(BLOCK, b"\0"))
            for j in range(length // BLOCK + 1):
                struct.pack_into("<Q", template, 0, j)
                f.write(template)
            os.fsync(f.fileno())
    return templates


def sendfile_server(library):
    """Serve exactly one fixed range per fixture on a private loopback listener."""
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        print(json.dumps({"bind": "127.0.0.1:%d" % listener.getsockname()[1]}), flush=True)
        for path in sorted(library.glob("Feature [0-9] (2025).mkv")):
            client, _ = listener.accept()
            with client, path.open("rb") as f:
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                client.settimeout(10)
                request = b""
                while b"\r\n\r\n" not in request:
                    data = client.recv(4096)
                    if not data or len(request) > 8192:
                        raise RuntimeError("incomplete request")
                    request += data
                client.setblocking(True)
                size = path.stat().st_size
                end = size - BLOCK
                client.sendall((
                    f"HTTP/1.1 206 Partial Content\r\nContent-Length: {end - BLOCK}\r\n"
                    f"Content-Range: bytes {BLOCK}-{end - 1}/{size}\r\n\r\n"
                ).encode())
                offset = BLOCK
                while offset < end:
                    sent = os.sendfile(client.fileno(), f.fileno(), offset, end - offset)
                    if not sent:
                        raise RuntimeError("short sendfile")
                    offset += sent
        # Keep /proc and the scope alive for the final samples.
        sys.stdin.buffer.read(1)


def api(address, method, path, body=None):
    conn = http.client.HTTPConnection(address, timeout=15)
    try:
        conn.request(method, "/api/v1/" + path, json.dumps(body) if body else None,
                     {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f"{path} returned HTTP {response.status}")
        return json.load(response)
    finally:
        conn.close()


def play_paths(address, count):
    api(address, "POST", "local/rescan")
    items = sorted(api(address, "GET", "local/unmatched")["items"], key=lambda x: x["filename"])
    if len(items) != count:
        raise RuntimeError(f"expected {count} files, found {len(items)}")
    paths = []
    for item in items:
        play = api(address, "POST", "streams/play",
                   {"media_id": item["media_id"], "info_hash": item["uid"]})
        url = urlsplit(play["direct_url"])
        if not url.path.startswith("/api/v1/local/media/"):
            raise RuntimeError("expected direct local playback")
        paths.append(url.path + "?" + url.query)
    return paths


def snapshot(pid):
    values = {}
    for name, keys in [
        ("status", ("VmRSS", "RssAnon", "VmHWM", "Threads")),
        ("smaps_rollup", ("Anonymous", "Rss")),
        ("io", ("read_bytes", "syscr")),
    ]:
        for line in Path(f"/proc/{pid}/{name}").read_text().splitlines():
            key, _, value = line.partition(":")
            if key in keys:
                values[key] = int(value.split()[0])
    return values


def charged(scope):
    """Anonymous memory and page cache charged to the whole scope, in KiB."""
    stat = dict(line.split() for line in (scope / "memory.stat").read_text().splitlines())
    return int(stat["anon"]) // 1024, int(stat["file"]) // 1024


def cpu(scope):
    return {k: int(v) for k, v in (line.split() for line in scope.read_text().splitlines())}


def transfer(address, path, template, length, mbps):
    conn = http.client.HTTPConnection(address, timeout=15)
    try:
        end = BLOCK + length
        start = time.monotonic()
        conn.request("GET", path, headers={"Range": f"bytes={BLOCK}-{end - 1}"})
        r = conn.getresponse()
        if (r.status != 206 or r.getheader("Content-Length") != str(length)
                or r.getheader("Content-Range") != f"bytes {BLOCK}-{end - 1}/{end + BLOCK}"):
            raise RuntimeError(f"incorrect HTTP {r.status} range response")
        step = 65536 if mbps else BLOCK
        for offset in range(0, length, BLOCK):
            struct.pack_into("<Q", template, 0, offset // BLOCK)
            for pos in range(0, BLOCK, step):
                expected = template if step == BLOCK else template[pos:pos + step]
                if r.read(step) != expected:
                    raise RuntimeError(f"wrong bytes at {offset + pos}")
                if mbps:
                    deadline = start + (offset + pos + step) * 8 / (mbps * 1e6)
                    time.sleep(max(0, deadline - time.monotonic()))
    finally:
        conn.close()


def set_cache(library, cold):
    """Cache every file, or none. Indexing has touched them by now."""
    buf = bytearray(MIB)
    for path in sorted(library.glob("*.mkv")):
        with path.open("rb") as f:
            if cold:
                os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                continue
            while f.readinto(buf):
                pass


def sample(home, binary, templates, length, mbps, cold):
    env = {"PATH": os.environ["PATH"], "HOME": str(home), "RUST_LOG": "error",
           "VELVET_NO_MDNS": "1", "VELVET_NO_UPDATE_CHECK": "1"}
    if binary:
        (home / "local.toml").write_text(f"""[brain]
enable_mdns=false
require_auth=false
update_check=false
[catalog]
warm_interval_mins=0
[scrapers]
builtin=false
[[local_libraries]]
name="Local"
id="bench"
kind="movies"
path={json.dumps(str(home.parent / "library"))}
""")
        cmd = [str(binary.resolve()), "serve", "--json", "--config", "local.toml",
               "--bind", "127.0.0.1:0", "--data-dir", "data", "--plugins-dir", "plugins",
               "--no-web-remote"]
    else:
        cmd = [sys.executable, str(Path(__file__).resolve()), "--reference-server"]
    prefix = ["systemd-run", "--user", "--quiet", "--scope", "env", "-i"]
    with subprocess.Popen(prefix + [f"{k}={v}" for k, v in env.items()] + cmd,
                          cwd=home, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
        try:
            address = json.loads(p.stdout.readline())["bind"]
            paths = play_paths(address, len(templates)) if binary else ["/"] * len(templates)
            group = Path(f"/proc/{p.pid}/cgroup").read_text().strip().split("::")[-1]
            scope = Path("/sys/fs/cgroup" + group) / "cpu.stat"
            if (not group.endswith(".scope")
                    or (scope.parent / "cgroup.procs").read_text().split() != [str(p.pid)]):
                raise RuntimeError("expected an isolated systemd user scope")
            # The listening receipt precedes background startup work.
            if binary:
                time.sleep(0.6)
                for _ in range(40):
                    initial = cpu(scope)["usage_usec"]
                    time.sleep(0.1)
                    if cpu(scope)["usage_usec"] - initial < 5000:
                        break
                else:
                    raise RuntimeError("server did not settle")
            # Check read_bytes in the output to detect eviction under
            # memory pressure.
            set_cache(home.parent / "library", cold)
            memory, cgroup, peak = [snapshot(p.pid)], [charged(scope.parent)], [0]
            done = threading.Event()

            def watch():
                while not done.wait(0.05):
                    peak[0] = max(peak[0], charged(scope.parent)[1])

            watcher = threading.Thread(target=watch)
            watcher.start()
            before = cpu(scope)
            client = time.process_time()
            start = time.monotonic()
            try:
                for path, template in zip(paths, templates, strict=True):
                    transfer(address, path, template, length, mbps)
                    memory.append(snapshot(p.pid))
                    cgroup.append(charged(scope.parent))
            finally:
                done.set()
                watcher.join()
            elapsed = time.monotonic() - start
            client = time.process_time() - client
            after = cpu(scope)
            time.sleep(0.2)
            memory.append(snapshot(p.pid))
            cgroup.append(charged(scope.parent))
            usage = {k: after[k] - before[k] for k in ("usage_usec", "user_usec", "system_usec")}
            gb = length * len(paths) / 1e9
            print(json.dumps(dict(name=str(binary or "sendfile"), rate=mbps, gb=gb, sec=elapsed,
                                  mbps=gb * 8000 / elapsed, cpu=usage["usage_usec"] / 1e6 / gb,
                                  cg=usage, client=client / elapsed, mem=memory,
                                  cg_anon=[c[0] for c in cgroup],
                                  cg_file=[c[1] for c in cgroup], cg_file_peak=max(peak[0], *(c[1] for c in cgroup)))), flush=True)
        finally:
            p.terminate()
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
                raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", type=Path, nargs="+")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--files", type=int, choices=range(1, 11), default=4)
    parser.add_argument("--mib", type=int, default=2048, help="range per file")
    parser.add_argument("--mbps", type=int, default=0, help="client pacing, 0 for unlimited")
    parser.add_argument("--cold", action="store_true", help="start with no file cached")
    parser.add_argument("--sendfile", action="store_true")
    args = parser.parse_args()
    if args.runs <= 0 or args.mib <= 0 or args.mbps < 0:
        parser.error("runs and MiB must be positive, Mbps nonnegative")
    length = args.mib * MIB
    target = Path("target").resolve()
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="velvet-stream-", dir=target) as root:
        templates = fixtures(Path(root) / "library", args.files, length)
        for _ in range(args.runs):
            for binary in args.binaries + ([None] if args.sendfile else []):
                with tempfile.TemporaryDirectory(dir=root) as home:
                    sample(Path(home), binary, templates, length, args.mbps, args.cold)


if __name__ == "__main__":
    if sys.argv[1:] == ["--reference-server"]:
        root = Path.cwd().parent
        if not root.name.startswith("velvet-stream-"):
            raise RuntimeError("expected a temporary benchmark directory")
        sendfile_server(root / "library")
    else:
        main()
