#!/usr/bin/env python3
"""Binary, boot, RSS and allocator footprint benchmark for a release `velvet-brain`.

Build first (same profile for both artifacts), then run:

    CARGO_BUILD_JOBS=6 cargo build --release -p velvet-brain \
        --bin velvet-brain --example runtime_footprint_bench
    python3 scripts/bench-runtime-footprint.py --plugins-dir <DIR>

`--plugins-dir` (or `VELVET_BENCH_PLUGINS_DIR`) must hold the real
`.component.wasm` plugins. Every brain runs against a throwaway config, data
directory and plugin copy with mDNS, the update check and catalog warming off.

Measured, per Tokio worker count (`--workers`, default `4,8`):

* `cold_health_ms` / `cold_peak_rss_mib`: exec to the first `200 /health` on a
  fresh data directory (empty `.cwasm` cache, so every plugin compiles) and
  the `VmHWM` at that moment, median of `--boots`.
* `warm_health_ms`: the same on the now-populated data directory.
* `steady_rss_mib` / `steady_anon_mib` / `peak_rss_mib`: `VmRSS`,
  `smaps_rollup` `Anonymous` and `VmHWM` of the last warm boot after
  `--settle` seconds and 50 `/health` requests.
* `multi_thread_alloc_ops_per_sec` and `concurrent_resolve_p95_ms` (plus their
  RSS): the `alloc-storm` and `resolve` modes of `runtime_footprint_bench`.

`binary_stripped_mib` is the brain's size on disk, and the run fails if the
binary still carries a `.symtab`.

`--allocator` preloads another allocator into the children only (this
interpreter keeps its own): `jemalloc`, `jemalloc-tuned` (`MALLOC_CONF`
`dirty_decay_ms:1000,muzzy_decay_ms:0,background_thread:true`) or `tcmalloc`.

Every value is printed as `METRIC name_w<workers>=value`; the 8-worker value
(or the largest worker count given) is repeated without the suffix.
"""

from __future__ import annotations

import argparse
import os
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import NoReturn

ROOT = Path(__file__).resolve().parent.parent
SUFFIX = ".component.wasm"
TUNED_JEMALLOC = "dirty_decay_ms:1000,muzzy_decay_ms:0,background_thread:true"


def fail(message: str) -> NoReturn:
    print(f"bench-runtime-footprint: {message}", file=sys.stderr)
    sys.exit(1)


def allocator_env(args: argparse.Namespace) -> dict[str, str]:
    if args.allocator == "glibc":
        return {}
    lib = Path(args.tcmalloc_lib if args.allocator == "tcmalloc" else args.jemalloc_lib)
    if not lib.is_file():
        fail(f"{lib} not found for --allocator {args.allocator}")
    env = {"LD_PRELOAD": str(lib)}
    if args.allocator == "jemalloc-tuned":
        env["MALLOC_CONF"] = TUNED_JEMALLOC
    return env


def child_env(home: Path, workers: int, extra: dict[str, str]) -> dict[str, str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "RUST_LOG": "error",
        "TOKIO_WORKER_THREADS": str(workers),
        "VELVET_NO_MDNS": "1",
        "VELVET_NO_UPDATE_CHECK": "1",
    }
    env.update(extra)
    return env


def has_symtab(binary: Path) -> bool:
    readelf = shutil.which("readelf") or fail("readelf is required to verify the binary is stripped")
    sections = subprocess.run(
        [readelf, "-S", "-W", str(binary)], check=True, capture_output=True, text=True
    ).stdout
    return ".symtab" in sections


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def health_ok(port: int, timeout: float = 0.25) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
            sock.settimeout(timeout)
            sock.sendall(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            return sock.recv(64).startswith(b"HTTP/1.1 200")
    except OSError:
        return False


def proc_kib(pid: int, name: str, key: str) -> int:
    for line in Path(f"/proc/{pid}/{name}").read_text().splitlines():
        if line.startswith(key):
            return int(line.split()[1])
    return 0


class Brain:
    """One throwaway brain installation (config, data dir, plugin copy)."""

    def __init__(self, binary: Path, plugins: Path, workers: int, extra_env: dict[str, str]):
        self.binary = binary
        self.dir = Path(tempfile.mkdtemp(prefix="velvet-footprint-"))
        self.port = free_port()
        self.env = child_env(self.dir / "home", workers, extra_env)
        (self.dir / "home").mkdir()
        staged = self.dir / "plugins"
        staged.mkdir()
        for component in sorted(plugins.glob(f"*{SUFFIX}")):
            shutil.copy(component, staged / component.name)
        (self.dir / "velvet.toml").write_text(
            "[brain]\n"
            'name = "Footprint Bench"\n'
            f'bind_addr = "127.0.0.1:{self.port}"\n'
            f'data_dir = "{self.dir / "data"}"\n'
            f'plugins_dir = "{staged}"\n'
            "enable_web_remote = false\n"
            "update_check = false\n\n"
            "[catalog]\nwarm_interval_mins = 0\nprewarm_artwork = false\n\n"
            "[segments]\nonline = false\n\n"
            f'[secrets]\npath = "{self.dir / "secrets.toml"}"\n'
        )

    def boot(self) -> tuple[subprocess.Popen, float]:
        """Start the brain; returns it with the exec-to-`200 /health` time in ms."""
        log = open(self.dir / "brain.log", "ab")
        started = time.perf_counter()
        proc = subprocess.Popen(
            [str(self.binary), "--config", str(self.dir / "velvet.toml")],
            env=self.env,
            cwd=self.dir,
            stdout=log,
            stderr=log,
        )
        log.close()
        deadline = started + 60
        while time.perf_counter() < deadline:
            if health_ok(self.port):
                return proc, (time.perf_counter() - started) * 1000
            if proc.poll() is not None:
                break
            time.sleep(0.001)
        stop(proc)
        return fail(f"brain never answered /health:\n{(self.dir / 'brain.log').read_text()[-2000:]}")

    def remove(self) -> None:
        shutil.rmtree(self.dir, ignore_errors=True)


def stop(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def boot_metrics(args: argparse.Namespace, workers: int, extra_env: dict[str, str]) -> dict[str, str]:
    cold, cold_peak, warm = [], [], []
    brain = None
    for _ in range(args.boots):
        if brain is not None:
            brain.remove()
        brain = Brain(args.brain_bin, args.plugins_dir, workers, extra_env)
        proc, elapsed = brain.boot()
        cold.append(elapsed)
        cold_peak.append(proc_kib(proc.pid, "status", "VmHWM:") / 1024)
        stop(proc)
    assert brain is not None
    steady = {}
    for index in range(args.boots):
        proc, elapsed = brain.boot()
        warm.append(elapsed)
        if index == args.boots - 1:
            time.sleep(args.settle)
            for _ in range(50):
                if not health_ok(brain.port, timeout=2):
                    stop(proc)
                    fail("brain stopped answering /health while settling")
            steady = {
                "steady_rss_mib": proc_kib(proc.pid, "status", "VmRSS:") / 1024,
                "steady_anon_mib": proc_kib(proc.pid, "smaps_rollup", "Anonymous:") / 1024,
                "peak_rss_mib": proc_kib(proc.pid, "status", "VmHWM:") / 1024,
            }
        stop(proc)
    brain.remove()
    metrics = {
        "cold_health_ms": f"{statistics.median(cold):.1f}",
        "cold_peak_rss_mib": f"{statistics.median(cold_peak):.1f}",
        "warm_health_ms": f"{statistics.median(warm):.1f}",
    }
    metrics.update({name: f"{value:.1f}" for name, value in steady.items()})
    return metrics


def bench_mode(args: argparse.Namespace, mode: str, workers: int, extra_env: dict[str, str]) -> dict[str, str]:
    home = Path(tempfile.mkdtemp(prefix="velvet-footprint-home-"))
    try:
        env = child_env(home, workers, extra_env)
        env["TMPDIR"] = str(home)
        command = [
            str(args.bench_bin),
            "--mode",
            mode,
            "--workers",
            str(workers),
            "--plugins-dir",
            str(args.plugins_dir),
        ]
        result = subprocess.run(command, env=env, capture_output=True, text=True)
        if result.returncode != 0:
            fail(f"{mode} (workers={workers}) exited {result.returncode}: {result.stderr.strip()}")
        metrics = {}
        for line in result.stdout.splitlines():
            if line.startswith("METRIC ") and "=" in line:
                name, value = line[len("METRIC ") :].split("=", 1)
                metrics[name] = value
        if not metrics:
            fail(f"{mode} (workers={workers}) printed no METRIC lines")
        return metrics
    finally:
        shutil.rmtree(home, ignore_errors=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=(__doc__ or "").split("\n\n")[0])
    parser.add_argument("--plugins-dir", type=Path, default=os.environ.get("VELVET_BENCH_PLUGINS_DIR"))
    parser.add_argument("--target-dir", type=Path, default=ROOT / "target")
    parser.add_argument("--brain-bin", type=Path)
    parser.add_argument("--bench-bin", type=Path)
    parser.add_argument("--allocator", choices=["glibc", "jemalloc", "jemalloc-tuned", "tcmalloc"], default="glibc")
    parser.add_argument("--jemalloc-lib", default="/usr/lib/libjemalloc.so.2")
    parser.add_argument("--tcmalloc-lib", default="/usr/lib/libtcmalloc_minimal.so.4")
    parser.add_argument("--workers", default="4,8", help="comma-separated Tokio worker counts")
    parser.add_argument("--boots", type=int, default=3, help="cold and warm boots per worker count")
    parser.add_argument("--settle", type=float, default=5.0, help="seconds before sampling steady RSS")
    args = parser.parse_args()

    if args.plugins_dir is None or not any(Path(args.plugins_dir).glob(f"*{SUFFIX}")):
        fail("no plugin components: pass --plugins-dir <DIR> or set VELVET_BENCH_PLUGINS_DIR")
    args.plugins_dir = Path(args.plugins_dir).resolve()
    release = args.target_dir.resolve() / "release"
    args.brain_bin = (args.brain_bin or release / "velvet-brain").resolve()
    args.bench_bin = (args.bench_bin or release / "examples" / "runtime_footprint_bench").resolve()
    for binary in (args.brain_bin, args.bench_bin):
        if not binary.is_file():
            fail(f"{binary} not found: build the release brain and the runtime_footprint_bench example first")
    if not all(value.strip().isdigit() and int(value) > 0 for value in args.workers.split(",")):
        fail("--workers takes comma-separated positive integers")
    worker_counts = sorted({int(value) for value in args.workers.split(",")})
    if has_symtab(args.brain_bin):
        fail(f"{args.brain_bin} still has a .symtab: not a stripped release binary")
    extra_env = allocator_env(args)

    per_worker: dict[int, dict[str, str]] = {}
    for workers in worker_counts:
        metrics = boot_metrics(args, workers, extra_env)
        metrics.update(bench_mode(args, "alloc-storm", workers, extra_env))
        metrics.update(bench_mode(args, "resolve", workers, extra_env))
        per_worker[workers] = metrics

    canonical = 8 if 8 in per_worker else worker_counts[-1]
    print(f"METRIC binary_stripped_mib={args.brain_bin.stat().st_size / (1024 * 1024):.2f}")
    for name, value in per_worker[canonical].items():
        print(f"METRIC {name}={value}")
    for workers, metrics in per_worker.items():
        for name, value in metrics.items():
            print(f"METRIC {name}_w{workers}={value}")


if __name__ == "__main__":
    main()
