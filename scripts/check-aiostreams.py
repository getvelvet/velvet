#!/usr/bin/env python3
"""Exercise the real AIOStreams server and NNTP engine without a paid account.

Linux only, using bubblewrap and generated media. See docs/AIOSTREAMS.md.
The launcher never reads a user's Brain or AIOStreams configuration. The
in-namespace test has no external network, writable host storage or host HOME.
"""

import argparse
import binascii
import contextlib
import email.utils
import functools
import http.client
import http.server
import json
import math
import os
import re
import secrets
import shutil
import socket
import socketserver
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
from pathlib import Path

LOCAL = "127.0.0.1"
AIO, INDEXER, NEWS, BRAIN = 3333, 4444, 5555, 7420
TITLE = "Fixture Movie"
IMDB = "tt9876543"
PART = 700_000
CASES = ("mp4", "mkv", "uhd", "missing")
RAR_VOLUMES = {"mkv": 3, "uhd": 1}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server-tree", required=True, type=Path, help="Built AIOStreams source tree")
    parser.add_argument("--engine", required=True, type=Path, help="Linux aiostreams-engine binary")
    parser.add_argument("--brain", type=Path, default=Path("target/debug/velvet-brain"))
    parser.add_argument("--tmdb-plugin", type=Path, help="Optional TMDb component for the live doctor check")
    parser.add_argument(
        "--case",
        choices=CASES,
        default="mp4",
        help="mp4, mkv in a split RAR without streamData, uhd in a single RAR, or missing articles",
    )
    args = parser.parse_args()
    required = ("node", "ffmpeg", "bwrap")
    if sys.platform != "linux" or not all(shutil.which(tool) for tool in required):
        parser.error("requires Linux with bubblewrap, Node and FFmpeg")
    # Only mount the compiled server, dependencies and metadata from the
    # provided checkout. In particular, never bind its .env or data directory.
    cmd = [
        "bwrap",
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/bin",
        "/bin",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/lib64" if Path("/usr/lib64").is_dir() else "usr/lib",
        "/lib64",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--dir",
        "/etc",
        "--file",
        "0",
        "/etc/hosts",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/sandbox",
        "--dir",
        "/fixtures",
        "--setenv",
        "HOME",
        "/sandbox",
        "--setenv",
        "PATH",
        "/tools:/usr/bin",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--tmpfs",
        "/app/data",
        "--chdir",
        "/tmp",
    ]
    files = {
        "/test.py": Path(__file__),
        "/tools/velvet-brain": args.brain,
        "/tools/aiostreams-engine": args.engine,
        "/tools/node": Path(shutil.which("node")),
        "/tools/ffmpeg": Path(shutil.which("ffmpeg")),
    }
    if args.tmdb_plugin:
        files["/fixtures/tmdb.component.wasm"] = args.tmdb_plugin
    for package in ("", "packages/core/", "packages/server/"):
        for item in ("node_modules", "package.json", "dist") if package else ("node_modules", "package.json"):
            files["/app/" + package + item] = args.server_tree / package / item
    for mount, path in files.items():
        if not path.exists():
            parser.error(f"missing input {path}")
        cmd += ["--ro-bind", str(path.resolve()), mount]
    # There is intentionally no command-line option to run this on the host.
    cmd += [
        "--",
        "/usr/bin/python3",
        "-I",
        "-u",
        "-c",
        "import runpy, sys; runpy.run_path('/test.py')['exercise'](sys.argv[1])",
        args.case,
    ]
    # AIOStreams resolves its internal Newznab addon via localhost.
    return subprocess.run(cmd, check=False, timeout=480, input=b"127.0.0.1 localhost\n").returncode


def media(case):
    """Return the expected video bytes and a plausible filename for the release."""
    subs = Path("cues.srt")
    middle = "00:00:55,000 --> 00:00:59,000" if case == "mkv" else "00:00:12,000 --> 00:00:17,000"
    closing = "00:01:55,000 --> 00:01:57,800" if case == "mkv" else "00:00:25,000 --> 00:00:27,800"
    subs.write_text(
        "1\n00:00:00,200 --> 00:00:03,000\nOpening cue\n\n"
        f"2\n{middle}\nMiddle cue\n\n"
        f"3\n{closing}\nClosing cue\n"
    )
    uhd = case == "uhd"
    suffix = "mp4" if case == "mp4" else "mkv"
    quality = "2160p.WEB-DL.HDR.HEVC" if uhd else "1080p.WEB-DL.H264"
    name = f"Fixture.Movie.2026.{quality}-VELVET.{suffix}"
    cmd = [
        "ffmpeg",
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-filter_threads",
        "1",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-i",
        str(subs),
        "-t",
        "120" if case == "mkv" else "28",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-c:a",
        "aac",
        "-threads",
        "2",
        "-g",
        "48",
        "-preset",
        "ultrafast",
    ]
    if uhd:
        cmd += [
            "-vf",
            "scale=3840:2160,format=yuv420p10le",
            "-c:v",
            "libx265",
            "-crf",
            "30",
            "-x265-params",
            (
                "pools=2:frame-threads=1:log-level=error:"
                "colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:hdr10=1:"
                "master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400"
            ),
        ]
    else:
        cmd += ["-c:v", "libx264", "-crf", "23"]
    if case == "mp4":
        cmd += ["-movflags", "+faststart"]
    else:
        cmd += ["-map", "2:s", "-c:s", "copy", "-metadata:s:s:0", "language=eng"]
    subprocess.run([*cmd, name], check=True, timeout=300)
    return name, Path(name).read_bytes()


def stored_rar(name, data, volumes):
    """A single stored file in RAR5 format (https://www.rarlab.com/technote.htm)."""

    def vint(n):
        return bytes([n]) if n < 128 else bytes([128 | (n & 127)]) + vint(n >> 7)

    def crc(data):
        return struct.pack("<I", binascii.crc32(data))

    def header(data):
        blob = vint(len(data)) + data
        return crc(blob) + blob

    # The NZB lists each volume separately. The RAR split points and
    # the NNTP article boundaries are independent.
    filename = name.encode()
    width = math.ceil(len(data) / volumes)
    result = []
    for i in range(volumes):
        piece = data[i * width : (i + 1) * width]
        more = i + 1 < volumes
        # Only volumes after the first carry a volume number.
        volume = b"\x00"
        if volumes > 1:
            volume = b"\x03" + vint(i) if i else b"\x01"
        archive = b"Rar!\x1a\x07\x01\x00" + header(b"\x01\x00" + volume)
        flags = 0x02 | (0x08 if i else 0) | (0x10 if more else 0)
        file = b"\x02" + vint(flags) + vint(len(piece)) + b"\x04" + vint(len(data))
        # The last part records the entire file's CRC. Earlier parts use their own.
        file += vint(0o100644) + crc(piece if more else data)
        file += b"\x00\x01" + vint(len(filename)) + filename
        suffix = ".rar" if volumes == 1 else f".part{i + 1:02d}.rar"
        end = header(b"\x05\x00" + vint(int(more)))
        result.append((Path(name).stem + suffix, archive + header(file) + piece + end))
    return result


def fixture_servers(title, files, *, missing=False):
    """One search result and one NZB listing all the multipart yEnc posts."""
    published = email.utils.formatdate(time.time() - 6 * 3600, usegmt=True)
    url = f"http://{LOCAL}:{INDEXER}/fixture.nzb"
    size = sum(len(data) for _, data in files)
    posts = {}
    entries = []
    for volume, (name, data) in enumerate(files, 1):
        parts = math.ceil(len(data) / PART)
        segments = []
        for n in range(1, parts + 1):
            ident = len(posts) + 1
            posts[ident] = (name, data, n, parts)
            length = min(PART, len(data) - (n - 1) * PART)
            segments.append(f'<segment bytes="{length}" number="{n}">test-{ident}@local.invalid</segment>')
        entries.append(
            f'<file poster="Fixture" date="1760000000" subject="[{volume}/{len(files)}] &quot;{name}&quot; yEnc (1/{parts})">'
            f"<groups><group>alt.binaries.test</group></groups><segments>{''.join(segments)}</segments></file>"
        )
    nzb = f"""<?xml version="1.0" encoding="UTF-8"?>
    <nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><head><meta type="name">{title}</meta></head>
    {"".join(entries)}</nzb>""".encode()
    caps = b"""<?xml version="1.0" encoding="UTF-8"?>
    <caps><server version="1.0" title="Fixture" strapline="Fixture" email="test@example.invalid"
    url="http://127.0.0.1:4444" image=""/><limits max="100" default="100"/>
    <registration available="no" open="no"/>
    <searching><search available="yes" supportedParams="q"/>
    <tv-search available="yes" supportedParams="q,season,ep,imdbid"/>
    <movie-search available="yes" supportedParams="q,imdbid,tmdbid"/></searching>
    <categories><category id="2000" name="Movies"><subcat id="2040" name="Movies/HD"/></category></categories></caps>"""
    rss = f"""<?xml version="1.0" encoding="UTF-8"?>
    <rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
    <channel><title>Fixture</title><link>{url}</link><newznab:response offset="0" total="1"/>
    <item><title>{title}</title><guid isPermaLink="false">fixture-1</guid><pubDate>{published}</pubDate>
    <link>{url}</link><category>Movies</category><size>{size}</size>
    <enclosure url="{url}" length="{size}" type="application/x-nzb"/>
    <newznab:attr name="category" value="2040"/><newznab:attr name="size" value="{size}"/>
    <newznab:attr name="imdb" value="{IMDB[2:]}"/></item></channel></rss>""".encode()
    grabs = []

    class Indexer(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            path = urllib.parse.urlsplit(self.path)
            action = urllib.parse.parse_qs(path.query).get("t", [""])[0]
            content = "application/xml"
            if path.path.startswith("/meta/"):
                content = "application/json"
                body = json.dumps(
                    {
                        "meta": {
                            "id": IMDB,
                            "imdb_id": IMDB,
                            "name": TITLE,
                            "type": "movie",
                            "releaseInfo": "2026",
                            "year": 2026,
                        }
                    }
                ).encode()
            elif path.path.startswith("/suggestion/"):
                content = "application/json"
                body = json.dumps(
                    {"d": [{"id": IMDB, "l": TITLE, "qid": "movie", "y": 2026}], "q": IMDB, "v": 1}
                ).encode()
            elif path.path == "/fixture.nzb" or action == "get":
                grabs.append(1)
                content, body = "application/x-nzb", nzb
            else:
                body = caps if action == "caps" else rss
            self.send_response(200)
            self.send_header("Content-Type", content)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    @functools.lru_cache(maxsize=96)
    def article(ident):
        name, data, n, parts = posts[ident]
        start = (n - 1) * PART
        raw = data[start : start + PART]
        shifted = raw.translate(bytes((i + 42) % 256 for i in range(256)))
        lines = []
        for at in range(0, len(shifted), 120):
            line = shifted[at : at + 120]
            for c in (61, 0, 10, 13, 9, 32, 46):
                line = line.replace(bytes([c]), b"=" + bytes([(c + 64) % 256]))
            lines.append(line)
        head = (
            f"=ybegin part={n} total={parts} line=128 size={len(data)} name={name}\r\n"
            f"=ypart begin={start + 1} end={start + len(raw)}\r\n"
        )
        tail = f"\r\n=yend size={len(raw)} part={n} pcrc32={binascii.crc32(raw):08x}"
        if n == parts:
            tail += f" crc32={binascii.crc32(data):08x}"
        return head.encode() + b"\r\n".join(lines) + tail.encode() + b"\r\n.\r\n"

    class News(socketserver.StreamRequestHandler):
        def handle(self):
            send = self.wfile.write
            codes = {b"STAT": 223, b"HEAD": 221, b"ARTICLE": 220, b"BODY": 222}
            # The engine can cancel in-flight requests on a seek.
            with contextlib.suppress(BrokenPipeError, ConnectionResetError):
                send(b"200 Fixture server ready\r\n")
                while line := self.rfile.readline(4096):
                    fields = line.split()
                    cmd = fields[0].upper() if fields else b""
                    if cmd == b"CAPABILITIES":
                        send(b"101 capabilities\r\nVERSION 2\r\nREADER\r\nPIPELINING\r\n.\r\n")
                    elif cmd == b"MODE":
                        send(b"200 reader\r\n")
                    elif cmd == b"QUIT":
                        send(b"205 closing\r\n")
                        return
                    elif cmd in codes:
                        match = re.fullmatch(rb"<test-(\d+)@local\.invalid>", fields[-1])
                        if missing or not match or (ident := int(match[1])) not in posts:
                            send(b"430 no article\r\n")
                            continue
                        name, _, n, parts = posts[ident]
                        send(f"{codes[cmd]} 0 <test-{ident}@local.invalid> fixture\r\n".encode())
                        if cmd in (b"ARTICLE", b"HEAD"):
                            send(
                                f'Message-ID: <test-{ident}@local.invalid>\r\nSubject: "{name}" yEnc ({n}/{parts})\r\n'.encode()
                            )
                            send(b"\r\n" if cmd == b"ARTICLE" else b".\r\n")
                        if cmd in (b"ARTICLE", b"BODY"):
                            send(article(ident))
                    else:
                        send(b"500 unsupported\r\n")

    for server in (
        http.server.ThreadingHTTPServer((LOCAL, INDEXER), Indexer),
        socketserver.ThreadingTCPServer((LOCAL, NEWS), News),
    ):
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
    return grabs


@contextlib.contextmanager
def running(port, command, **options):
    with subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **options) as child:
        try:
            deadline = time.monotonic() + 30
            while child.poll() is None and time.monotonic() < deadline:
                try:
                    with socket.create_connection((LOCAL, port), timeout=1):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise SystemExit(f"{command[0]} did not start")
            yield
        finally:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()


def request(port, path, payload=None, *, method=None, headers=None, limit=1024**2):
    body = json.dumps(payload).encode() if payload is not None else None
    with contextlib.closing(http.client.HTTPConnection(LOCAL, port, timeout=55)) as conn:
        conn.request(
            method or ("POST" if body else "GET"),
            path,
            body,
            {"Content-Type": "application/json"} if body else headers or {},
        )
        reply = conn.getresponse()
        return reply.status, {k.lower(): v for k, v in reply.getheaders()}, reply.read(limit)


def api(port, path, payload=None, *, expected=200):
    status, _, raw = request(port, path, payload)
    assert status == expected, f"HTTP {status}, expected {expected} on port {port}"
    if port == BRAIN:
        assert all(
            part not in raw for part in (b"/stremio/", b"/api/v1/engine/", b"/api/v1/debrid/playback/")
        )
    return json.loads(raw) if raw else None


def install(auth, case):
    config = {
        "sortCriteria": {"global": []},
        "formatter": {"id": "gdrive"},
        "services": [{"id": "aiostreams", "enabled": True, "credentials": {"aiostreamsAuth": auth}}],
        "presets": [
            {
                "type": "newznab",
                "instanceId": "fixture",
                "enabled": True,
                "options": {
                    "name": "Fixture indexer",
                    "api": {"url": f"http://{LOCAL}:{INDEXER}/api"},
                    "timeout": 12000,
                    "services": ["aiostreams"],
                },
            }
        ],
    }
    user = api(AIO, "/api/v1/user", {"config": config, "password": secrets.token_hex(20)}, expected=201)[
        "data"
    ]
    base = f"/stremio/{user['uuid']}/{user['encryptedPassword']}"
    # Confirm the expected upstream response shape without pressing play.
    stream = api(AIO, base + "/stream/movie/" + IMDB + ".json")["streams"][0]
    assert "url" in stream and ("streamData" in stream) == (case != "mkv")
    added = subprocess.run(
        [
            "velvet-brain",
            "addon",
            "add",
            "aio",
            "--allow-private-network",
            "--timeout-ms",
            "15000",
            "--config",
            "velvet.toml",
            "--json",
        ],
        input=f"http://{LOCAL}:{AIO}{base}/manifest.json\n".encode(),
        capture_output=True,
        timeout=40,
        check=True,
    )
    assert base.encode() not in added.stdout + added.stderr
    assert json.loads(added.stdout)["addon"]["playback_links"]


def exercise(case):
    name, film = media("mp4" if case == "missing" else case)
    print(f"{case}: generated {len(film):,} bytes")
    files = stored_rar(name, film, RAR_VOLUMES[case]) if case in RAR_VOLUMES else [(name, film)]
    grabs = fixture_servers(Path(name).stem, files, missing=case == "missing")
    auth = "fixture:" + secrets.token_hex(18)
    env = dict(
        os.environ,
        BASE_URL=f"http://{LOCAL}:{AIO}",
        PORT=str(AIO),
        SECRET_KEY=secrets.token_hex(32),
        AIOSTREAMS_AUTH=auth,
        TORRENT_ENGINE="false",
        USENET_ENGINE="true",
        USENET_PROVIDERS=json.dumps(
            [{"id": "fixture", "host": LOCAL, "port": NEWS, "tls": False, "maxConnections": 6, "priority": 0}]
        ),
        PROVIDE_STREAM_DATA="false" if case == "mkv" else "true",
        REQUEST_URL_MAPPINGS=json.dumps(
            {
                key: f"http://{LOCAL}:{INDEXER}"
                for key in (
                    "https://v3-cinemeta.strem.io",
                    "https://v3.sg.media-imdb.com",
                )
            }
        ),
        NODE_ENV="production",
        ENGINE_PATH="/tools/aiostreams-engine",
    )
    Path("velvet.toml").write_text(
        # Keep the default relative data directory to exercise FFmpeg's working directory.
        f'[brain]\nbind_addr="{LOCAL}:{BRAIN}"\nplugins_dir="/fixtures"\n'
        "require_auth=false\nenable_mdns=false\nupdate_check=false\n"
    )
    with running(AIO, ["node", "packages/server/dist/server.js"], cwd="/app", env=env):
        # Satisfy catalog setup in this isolated instance. All lookups have an explicit id.
        os.environ["VELVET_TMDB_API_KEY"] = secrets.token_hex(16)
        if case == "mp4":
            # Even a peer eligible for LAN buffering should get only the addon relay.
            os.environ.update(VELVET_LAN_IGNITION="loopback", VELVET_LAN_READAHEAD="buffer")
        install(auth, case)
        assert not grabs, "setup fetched an NZB"
        with running(BRAIN, ["velvet-brain", "serve", "--config", "velvet.toml"]):
            check_playback(film, case, grabs)


def watch_resource(root, url, *, at=None, limit=1024**2, expected=200):
    assert url.startswith(root + "/"), "expected a Brain-relative Watch Here URL"
    headers = {"Range": f"bytes={at}-{at + 8191}"} if at is not None else {}
    status, _, data = request(BRAIN, url, headers=headers, limit=limit)
    assert status == expected, f"Watch Here media HTTP {status}, expected {expected}"
    return data


def decode(data):
    # Check actual decoded audio and video frames, including after an HLS seek.
    decoded = subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-threads",
            "1",
            "-i",
            "pipe:0",
            "-map",
            "0:v:0",
            "-map",
            "0:a:0",
            "-t",
            "0.4",
            "-c:v",
            "rawvideo",
            "-threads",
            "1",
            "-f",
            "framehash",
            "pipe:1",
        ],
        input=data,
        capture_output=True,
        timeout=30,
        check=True,
    )
    assert {line.split(b",", 1)[0] for line in decoded.stdout.splitlines() if not line.startswith(b"#")} == {
        b"0",
        b"1",
    }


def check_remux(root, url, limit):
    # Velvet serves either the full VOD timeline or a growing EVENT playlist.
    deadline = time.monotonic() + 65
    while True:
        playlist = watch_resource(root, url).decode()
        assert playlist.startswith("#EXTM3U") and "://" not in playlist
        if "#EXT-X-ENDLIST" in playlist:
            break
        assert time.monotonic() < deadline, "HLS timeline did not complete"
        time.sleep(0.5)
    match = re.search(r'#EXT-X-MAP:URI="([^"]+)"', playlist)
    parts = [line for line in playlist.splitlines() if line and not line.startswith("#")]
    assert match and len(parts) >= 3, "expected init and three or more HLS fragments"
    init = watch_resource(root, urllib.parse.urljoin(url, match.group(1)))
    assert b"ftyp" in init
    for part in [parts[0], parts[len(parts) // 2], parts[-1]]:
        fragment = watch_resource(root, urllib.parse.urljoin(url, part), limit=limit)
        assert b"moof" in fragment
        decode(init + fragment)


def check_captions(tracks, root):
    sub = next((item for item in tracks.get("subtitles", []) if item["origin"] == "embedded"), None)
    assert sub and sub["lang"] == "en", "expected embedded English subtitles"
    url = sub["vtt_url"]
    assert sub.get("progressive"), "expected windowed WebVTT"
    sep = "&" if "?" in url else "?"
    for start, cues in ((0, (b"Opening cue", b"Middle cue")), (60, (b"Closing cue",))):
        vtt = watch_resource(root, f"{url}{sep}from={start}")
        assert vtt.startswith(b"WEBVTT")
        for cue in cues:
            assert cue in vtt, f"missing {cue.decode()} in window at {start}s"


def check_watch(title, candidate, play, film, case):
    if case == "mkv":
        tracks = "/api/v1/streams/" + play["playback_id"]
        check_captions(api(BRAIN, tracks + "/tracks"), tracks)
    screen = {
        "form": "phone",
        "mse": True,
        "audio_decode": ["aac"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1080,
    }
    session = api(
        BRAIN, "/api/v1/watch", {"screen": screen, "media": {**title, "stream_id": candidate["id"]}}
    )
    root = "/api/v1/watch/" + session["sid"]
    lane = session["lane"]
    print(f"Watch Here chose {lane} for a 1080p H.264 screen.")
    assert lane == {"mp4": "direct", "mkv": "remux", "uhd": "handoff"}[case]
    if lane == "direct":
        data = watch_resource(root, session["url"], limit=len(film) + 1)
        assert data == film
        decode(data)
    elif lane == "remux":
        check_captions(session, root)
        check_remux(root, session["url"], len(film))
    # The phone still owns its hold when the TV lets go. Its external
    # player gets a separate revocable ticket for exactly the same file.
    api(BRAIN, "/api/v1/streams/release", {"lease_id": play["lease_id"]}, expected=204)
    ticket = api(BRAIN, root + "/handoff", {})["url"]
    middle = len(film) // 2
    assert watch_resource(root, ticket, at=middle, expected=206) == film[middle : middle + 8192]
    api(BRAIN, root + "/handoff/revoke", {}, expected=204)
    watch_resource(root, ticket, at=middle, expected=404)
    api(BRAIN, root + "/end", {}, expected=204)


def check_doctor(code, attempts):
    if not Path("/fixtures/tmdb.component.wasm").is_file():
        return
    doctor = subprocess.run(
        ["velvet-brain", "doctor", "--config", "velvet.toml", "--json"],
        capture_output=True,
        timeout=25,
        check=True,
    )
    report = json.loads(doctor.stdout)
    assert report["brain_reachable"] and not report["needs_setup"]
    if os.getenv("VELVET_LAN_READAHEAD") == "buffer":
        assert report["readahead"]["mode"] == "buffer"
    outcomes = report["addons"][0]["recent_plays"]
    assert len(outcomes) == attempts
    assert all(set(item) == {"code", "age_secs"} and item["code"] == code for item in outcomes)
    print(f"Live doctor confirmed setup and {attempts} redacted {code} results.")


def check_playback(film, case, grabs):
    status = api(BRAIN, "/api/v1/setup/status")
    assert status["playback_addon_configured"] and not status["needs_setup"]
    title = {
        "media_id": "movie:9876543",
        "ids": {"imdb": IMDB, "tmdb": 9876543},
        "kind": "movie",
        "title": TITLE,
        "year": 2026,
    }
    result = api(BRAIN, "/api/v1/streams/resolve", title)
    candidate = result["candidates"][0]
    assert not candidate.get("direct_url") and not candidate.get("info_hash")
    if case in ("mp4", "mkv"):
        # Exercise both the structured metadata and the formatter's ready marker.
        assert result["auto_play"]["id"] == candidate["id"]
        assert candidate["cached"] is True and candidate["score"] > 0 and not candidate.get("veto")
    assert not grabs, "search fetched an NZB"
    body = {"media_id": title["media_id"], "candidate": candidate, "stream_id": candidate["id"]}
    if case == "missing":
        for _ in range(3):
            error = api(BRAIN, "/api/v1/streams/play", body, expected=502)
            assert error["code"] == "ADDON_SOURCE_GONE" and "direct_url" not in error
        check_doctor("ADDON_SOURCE_GONE", 3)
        assert len(grabs) == 1, f"expected one NZB grab, saw {len(grabs)}"
        print("Missing articles gave one failure and two cached failures with one NZB grab.")
        return
    play = api(BRAIN, "/api/v1/streams/play", body)
    assert not play.get("lan_stream_url"), "relayed media must not use the LAN proxy"
    url = urllib.parse.urlsplit(play["direct_url"])
    assert url.hostname == LOCAL and url.port == BRAIN
    assert url.path.startswith("/api/v1/addons/media/")
    path = url.path + "?" + url.query
    code, head, _ = request(BRAIN, path, method="HEAD")
    assert code == 200 and int(head["content-length"]) == len(film)
    assert head["content-type"] == ("video/mp4" if case == "mp4" else "video/x-matroska")
    offsets = [len(film) * pct // 100 for pct in (0, 50, 90, 12, 99, 88, 5, 75, 77, 18)]
    # Center a 64 KiB read on each split to catch omissions or duplicated bytes.
    volumes = RAR_VOLUMES.get(case, 1)
    width = math.ceil(len(film) / volumes)
    offsets.extend(i * width - 32768 for i in range(1, volumes))
    for first in offsets:
        last = first + 65535
        code, head, data = request(BRAIN, path, headers={"Range": f"bytes={first}-{last}"})
        assert code == 206 and data == film[first : last + 1], f"bad seek to byte {first}"
        assert head["content-range"] == f"bytes {first}-{last}/{len(film)}"
    code, _, data = request(BRAIN, path, limit=len(film) + 1)
    assert code == 200 and data == film
    api(BRAIN, "/api/v1/streams/release", {"lease_id": play["lease_id"]}, expected=204)
    assert request(BRAIN, path, headers={"Range": "bytes=0-0"})[0] == 404
    replay = api(BRAIN, "/api/v1/streams/play", body)
    assert replay["lease_id"] != play["lease_id"]
    check_doctor("RESOLVED", 2)
    check_watch(title, candidate, replay, film, case)
    assert len(grabs) == 1, f"expected one NZB grab, saw {len(grabs)}"
    print(f"Setup, {len(offsets)} seeks, full file, replay, Watch Here and handoff passed with one NZB grab.")


if __name__ == "__main__":
    sys.exit(main())
