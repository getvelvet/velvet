#!/usr/bin/env bash
# Package and sideload Velvet for LG webOS (`client-tv/webos/`) onto an LG TV over SSH.
# Works with zero external SDKs (no ares-cli required) on both Developer Mode (port 9922)
# and rooted (port 22) TVs. Rebuilds `zig build wasm` automatically when `--build` is passed, or
# installs a prebuilt package (such as velvet-webos.ipk from GitHub Releases) with `--ipk PATH`.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="$ROOT_DIR/client-tv/webos"
OUT_DIR="$ROOT_DIR/client-tv/webos/dist"

TV_IP="${VELVET_WEBOS_IP:-}"
SSH_USER="${VELVET_WEBOS_USER:-}"
SSH_PORT="${VELVET_WEBOS_PORT:-}"
SSH_KEY="${VELVET_WEBOS_KEY:-}"
PACK_ONLY=0
NO_LAUNCH=0
BUILD_WASM=0
USE_ROOT=0
DEBUG_PKG=0
VERSION_OVERRIDE=""
IPK_ARG=""

usage() {
  cat <<USAGE
Usage: $0 --tv IP [--user USER] [--port PORT] [--key KEY_PATH] [--version X.Y.Z] [--root] [--build] [--debug] [--pack-only] [--no-launch]
       $0 --ipk PATH --tv IP [--user USER] [--port PORT] [--key KEY_PATH] [--root] [--no-launch]

  --ipk PATH   Install a prebuilt Velvet .ipk as is; needs no Zig build or Wasm core.
               With --pack-only, check the package and stop.
USAGE
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --tv) TV_IP="$2"; shift 2 ;;
    --user) SSH_USER="$2"; shift 2 ;;
    --port) SSH_PORT="$2"; shift 2 ;;
    --key) SSH_KEY="$2"; shift 2 ;;
    --version) VERSION_OVERRIDE="$2"; shift 2 ;;
    --ipk)
      if [[ -z "${2:-}" ]]; then
        echo "Error: --ipk needs the path of a .ipk file" >&2
        exit 2
      fi
      IPK_ARG="$2"; shift 2
      ;;
    --pack-only) PACK_ONLY=1; shift ;;
    --no-launch) NO_LAUNCH=1; shift ;;
    --build) BUILD_WASM=1; shift ;;
    --root) USE_ROOT=1; shift ;;
    --debug) DEBUG_PKG=1; shift ;;
    -h|--help)
      usage
      exit 0
      ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

if [[ "$PACK_ONLY" -eq 0 && -z "$TV_IP" ]]; then
  echo "Error: pass --tv <TV_IP> or set VELVET_WEBOS_IP (or use --pack-only)" >&2
  exit 2
fi

if [[ -n "$IPK_ARG" && ( "$BUILD_WASM" -eq 1 || "$DEBUG_PKG" -eq 1 || -n "$VERSION_OVERRIDE" ) ]]; then
  echo "Error: --ipk installs a package as is; drop --build, --debug, and --version" >&2
  exit 2
fi

if [[ "$BUILD_WASM" -eq 1 ]]; then
  (cd "$ROOT_DIR/client-tv/engine" && zig build wasm)
  mkdir -p "$APP_DIR/wasm"
  cp "$ROOT_DIR/client-tv/engine/zig-out/web/velvet_core.wasm" "$APP_DIR/wasm/"
  cp "$ROOT_DIR/client-tv/engine/zig-out/web/velvet_core_simd.wasm" "$APP_DIR/wasm/"
  cp "$ROOT_DIR/client-tv/engine/zig-out/web/abi_layout.js" "$APP_DIR/js/abi_layout.js"
  # Gate the exact copied artifacts (MVP + SIMD cores, ABI v2 layout) before anything ships.
  if ! command -v node >/dev/null 2>&1; then
    echo "Error: node is required to verify the freshly built Wasm cores" >&2
    exit 1
  fi
  node --test "$ROOT_DIR/client-tv/webos/tests/core-and-captions.test.mjs"
fi

STAGE_DIR=""
cleanup_stage() {
  if [[ -n "$STAGE_DIR" && -d "$STAGE_DIR" ]]; then
    rm -rf "$STAGE_DIR"
  fi
}
trap cleanup_stage EXIT

# 1. Take a prebuilt .ipk as is (staged privately and validated before upload), or pack one.
if [[ -n "$IPK_ARG" ]]; then
  if [[ -L "$IPK_ARG" ]]; then
    echo "Error: --ipk must be a regular file, not a symlink: $IPK_ARG" >&2
    exit 1
  fi
  if [[ ! -f "$IPK_ARG" ]]; then
    echo "Error: --ipk file not found (or not a regular file): $IPK_ARG" >&2
    exit 1
  fi
  STAGE_DIR="$(mktemp -d)"
  STAGED_IPK="$STAGE_DIR/package.ipk"
  IPK_META="$(python3 -I - "$IPK_ARG" "$STAGED_IPK" <<'PYEOF'
import hashlib, io, json, os, re, stat, sys, tarfile

src_path = sys.argv[1]
dst_path = sys.argv[2]


def refuse(why):
    raise SystemExit(f"Error: refusing {src_path}: {why}")


flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
try:
    fd = os.open(src_path, flags)
except OSError as exc:
    refuse(f"cannot open safely ({exc})")
try:
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        refuse("not a regular file")
    with os.fdopen(fd, "rb") as fh:
        raw = fh.read(128 * 1024 * 1024 + 1)
except BaseException:
    try:
        os.close(fd)
    except OSError:
        pass
    raise

if len(raw) > 128 * 1024 * 1024:
    refuse("larger than 128 MiB")
if not raw.startswith(b"!<arch>\n"):
    refuse("not an .ipk (ar) archive")

members = {}
pos = 8
while pos + 60 <= len(raw):
    header = raw[pos : pos + 60]
    if header[58:60] != b"\x60\n" or not re.fullmatch(rb"[0-9]+ *", header[48:58]):
        refuse("corrupt ar header")
    size = int(header[48:58])
    body = raw[pos + 60 : pos + 60 + size]
    if len(body) != size:
        refuse("truncated archive")
    member_name = header[:16].decode("ascii", "replace").strip().rstrip("/")
    if not member_name or member_name in members:
        refuse(f"duplicate or invalid ar member {member_name!r}")
    members[member_name] = body
    pos += 60 + size + size % 2
if pos != len(raw):
    refuse("trailing bytes in ar archive")
unknown_members = set(members) - {"debian-binary", "control.tar.gz", "data.tar.gz"}
if unknown_members:
    refuse(f"unexpected ar members: {sorted(unknown_members)!r}")
if "data.tar.gz" not in members:
    refuse("no data.tar.gz inside")

# A rooted TV unpacks this as root, so only plain files and folders under usr/palm/applications/<app_id>/ may be in it.
appinfos = []
app_dirs = set()
total_data_size = 0
max_data_size = 256 * 1024 * 1024
try:
    with tarfile.open(fileobj=io.BytesIO(members["data.tar.gz"]), mode="r:gz") as tf:
        for member in tf:
            parts = [p for p in member.name.split("/") if p not in ("", ".")]
            if member.name.startswith("/") or ".." in parts:
                refuse(f"unexpected path in package: {member.name!r}")
            if not (member.isreg() or member.isdir()):
                refuse(f"links and special files are not allowed: {member.name!r}")
            if member.mode & 0o6000:
                refuse(f"special mode bits are not allowed: {member.name!r}")
            if member.size < 0:
                refuse(f"invalid member size: {member.name!r}")
            total_data_size += member.size
            if total_data_size > max_data_size:
                refuse("uncompressed package contents exceed 256 MiB")
            if len(parts) <= 3:
                if parts != ["usr", "palm", "applications"][: len(parts)] or not member.isdir():
                    refuse(f"unexpected path in package: {member.name!r}")
                continue
            if parts[:3] != ["usr", "palm", "applications"]:
                refuse(f"unexpected path in package: {member.name!r}")
            app_dirs.add(parts[3])
            if parts[4:] == ["appinfo.json"] and member.isreg():
                appinfos.append(json.loads(tf.extractfile(member).read(1 << 20)))
except (tarfile.TarError, EOFError, OSError, ValueError) as exc:
    refuse(f"unreadable package contents ({exc})")

if len(appinfos) != 1 or not isinstance(appinfos[0], dict):
    refuse("expected exactly one appinfo.json")
app_id = str(appinfos[0].get("id", ""))
version = str(appinfos[0].get("version", ""))
if not re.fullmatch(r"tv\.getvelvet(?:\.[a-z0-9-]{1,32})?", app_id):
    refuse(f"not a Velvet package (app id {app_id!r})")
if app_dirs != {app_id}:
    refuse("app id does not match the package layout")
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    refuse(f"invalid version {version!r}")

if "control.tar.gz" in members:
    total_control_size = 0
    control_files = 0
    try:
        with tarfile.open(fileobj=io.BytesIO(members["control.tar.gz"]), mode="r:gz") as ctf:
            for member in ctf:
                parts = [p for p in member.name.split("/") if p not in ("", ".")]
                if member.name.startswith("/") or ".." in parts:
                    refuse(f"unexpected path in control archive: {member.name!r}")
                if not (member.isreg() or member.isdir()):
                    refuse(f"links and special files are not allowed in control archive: {member.name!r}")
                if member.mode & 0o6000:
                    refuse(f"special mode bits are not allowed in control archive: {member.name!r}")
                if member.size < 0:
                    refuse(f"invalid control member size: {member.name!r}")
                total_control_size += member.size
                if total_control_size > (1 << 20):
                    refuse("uncompressed control archive exceeds 1 MiB")
                if not parts:
                    if not member.isdir():
                        refuse(f"unexpected entry in control archive: {member.name!r}")
                    continue
                if parts != ["control"] or not member.isreg():
                    refuse(f"unexpected entry in control archive: {member.name!r}")
                control_files += 1
                control_text = ctf.extractfile(member).read(1 << 20).decode("utf-8", "strict")
                for line in control_text.splitlines():
                    if line.startswith("Package:"):
                        pkg = line.split(":", 1)[1].strip()
                        if pkg != app_id:
                            refuse(f"control Package {pkg!r} does not match app id {app_id!r}")
    except (tarfile.TarError, EOFError, OSError, UnicodeDecodeError, ValueError) as exc:
        refuse(f"unreadable control archive ({exc})")
    if control_files != 1:
        refuse("expected exactly one control file in control.tar.gz")

digest = hashlib.sha256(raw).hexdigest()
out_fd = os.open(dst_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(out_fd, "wb") as out_fh:
    out_fh.write(raw)
print(f"{app_id}|{version}|{digest}")
PYEOF
)"
  IFS="|" read -r APP_ID APP_VERSION IPK_SHA256 <<< "$IPK_META"
  IPK_PATH="$STAGED_IPK"
  echo "Using prebuilt: $IPK_ARG ($(du -h "$IPK_PATH" | cut -f1)) [id=$APP_ID version=$APP_VERSION sha256=${IPK_SHA256:0:12}]"
else
if [[ ! -f "$APP_DIR/wasm/velvet_core.wasm" ]]; then
  echo "Error: $APP_DIR/wasm/velvet_core.wasm missing; rerun with --build, or pass a release package with --ipk" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"

# Pack .ipk cleanly from an explicit allowlist, rejecting symlinks and unsafe IDs.
PACK_META="$(python3 - "$APP_DIR" "$OUT_DIR" "$DEBUG_PKG" "$VERSION_OVERRIDE" <<'PYEOF'
import io, json, os, re, sys, tarfile, time
from pathlib import Path

app_dir = Path(sys.argv[1]).resolve()
out_dir = Path(sys.argv[2]).resolve()
debug_pkg = sys.argv[3] == "1"
version_override = sys.argv[4].strip()

appinfo = json.loads((app_dir / "appinfo.json").read_text(encoding="utf-8"))
app_id = str(appinfo["id"])
version = version_override if version_override else str(appinfo["version"])
appinfo["version"] = version

if not re.fullmatch(r"[a-z0-9][a-z0-9._-]{2,64}", app_id):
    raise SystemExit(f"Refusing invalid app_id: {app_id!r}")
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    raise SystemExit(f"Refusing invalid webOS version (must be MAJOR.MINOR.PATCH): {version!r}")

appinfo["inspectable"] = bool(debug_pkg)

ALLOWED_TOP = {"appinfo.json", "index.html", "styles.css", "assets", "audio", "fonts", "js", "wasm"}

def ar_entry(name: str, data: bytes) -> bytes:
    hdr = f"{name:<16}{int(time.time()):<12}{'0':<6}{'0':<6}{'100644':<8}{len(data):<10}\x60\n".encode("ascii")
    return hdr + data + (b"\n" if len(data) % 2 else b"")

def make_tgz(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for rel, content in sorted(files.items()):
            ti = tarfile.TarInfo(name=rel)
            ti.size = len(content)
            ti.mode = 0o644
            ti.mtime = int(time.time())
            tf.addfile(ti, io.BytesIO(content))
    return buf.getvalue()

prefix = f"./usr/palm/applications/{app_id}"
data_files = {}
for p in sorted(app_dir.rglob("*")):
    if p.is_symlink():
        raise SystemExit(f"Refusing symlink in webOS package: {p}")
    if p.is_dir():
        continue
    rel = p.relative_to(app_dir)
    if rel.parts[0] not in ALLOWED_TOP:
        continue
    if p.name == ".DS_Store":
        continue
    if rel.as_posix() == "appinfo.json":
        data_files[f"{prefix}/appinfo.json"] = (json.dumps(appinfo, indent=2) + "\n").encode("utf-8")
    elif rel.as_posix() == "js/app.js":
        app_js = p.read_text(encoding="utf-8")
        stamped_js, count = re.subn(
            r'(?m)^([ \t]*var APP_VERSION = )"[^"]+";$',
            rf'\g<1>"{version}";',
            app_js,
        )
        if count != 1:
            raise SystemExit(
                f"Refusing to pack: expected exactly one APP_VERSION declaration in js/app.js, found {count}"
            )
        data_files[f"{prefix}/js/app.js"] = stamped_js.encode("utf-8")
    else:
        data_files[f"{prefix}/{rel.as_posix()}"] = p.read_bytes()

if f"{prefix}/js/app.js" not in data_files:
    raise SystemExit("Refusing to pack: missing js/app.js in webOS app directory")

# Ship project licenses (AGPL-3.0-only + MIT protocol/WIT) and third-party notices
# (including Kiln MIT notice compiled into Wasm) inside standalone IPKs.
repo_root = app_dir.parent.parent
for dest_name, rel_src in (
    ("LICENSE", Path("LICENSE")),
    ("LICENSE-MIT", Path("docs") / "legal" / "LICENSE-MIT"),
    ("THIRD_PARTY_NOTICES.md", Path("docs") / "legal" / "THIRD_PARTY_NOTICES.md"),
):
    src_path = repo_root / rel_src
    if not src_path.is_file():
        raise SystemExit(f"Missing required license/notice file: {src_path}")
    data_files[f"{prefix}/{dest_name}"] = src_path.read_bytes()

data_tgz = make_tgz(data_files)
control = (
    f"Package: {app_id}\n"
    f"Version: {version}\n"
    f"Section: misc\n"
    f"Priority: optional\n"
    f"Architecture: all\n"
    f"Installed-Size: {len(data_tgz)}\n"
    f"Maintainer: Velvet <https://github.com/getvelvet/velvet>\n"
    f"Description: Velvet cinema TV client for LG webOS\n"
    f"webOS-Package-Format-Version: 2\n"
    f"webOS-Packager-Version: 1.0.0\n"
).encode("utf-8")
control_tgz = make_tgz({"./control": control})

ipk_bytes = (
    b"!<arch>\n"
    + ar_entry("debian-binary", b"2.0\n")
    + ar_entry("control.tar.gz", control_tgz)
    + ar_entry("data.tar.gz", data_tgz)
)
out_path = out_dir / f"{app_id}_{version}_all.ipk"
out_path.write_bytes(ipk_bytes)
print(f"{out_path}|{app_id}|{version}")
PYEOF
)"

IFS="|" read -r IPK_PATH APP_ID APP_VERSION <<< "$PACK_META"
echo "Packed: $IPK_PATH ($(du -h "$IPK_PATH" | cut -f1)) [id=$APP_ID version=$APP_VERSION debug=$DEBUG_PKG]"
fi
if [[ "$PACK_ONLY" -eq 1 ]]; then
  exit 0
fi

# 2. Select transport explicitly (Developer Mode port 9922 default; --root for port 22).
port_open() {
  python3 -c 'import socket,sys; s=socket.socket(); s.settimeout(1.5); sys.exit(0 if s.connect_ex((sys.argv[1], int(sys.argv[2])))==0 else 1)' "$1" "$2"
}
DEFAULT_DEV_KEY="$HOME/.config/velvet/webos_tv_key"
DEFAULT_ROOT_KEY="$HOME/.config/velvet/webos_tv_root_ed25519"
if [[ -z "$SSH_PORT" ]]; then
  if [[ "$USE_ROOT" -eq 1 ]] && port_open "$TV_IP" 22; then
    SSH_PORT=22
    SSH_USER="${SSH_USER:-root}"
    if [[ -z "$SSH_KEY" && -f "$DEFAULT_ROOT_KEY" ]]; then
      SSH_KEY="$DEFAULT_ROOT_KEY"
    fi
  elif [[ -n "$SSH_KEY" || -f "$DEFAULT_DEV_KEY" ]] && port_open "$TV_IP" 9922; then
    SSH_PORT=9922
    SSH_USER="${SSH_USER:-prisoner}"
    SSH_KEY="${SSH_KEY:-$DEFAULT_DEV_KEY}"
  elif [[ -f "$DEFAULT_ROOT_KEY" ]] && port_open "$TV_IP" 22; then
    SSH_PORT=22
    SSH_USER="${SSH_USER:-root}"
    SSH_KEY="${SSH_KEY:-$DEFAULT_ROOT_KEY}"
  else
    SSH_PORT=9922
    SSH_USER="${SSH_USER:-prisoner}"
  fi
fi

SSH_BASE=(-o BatchMode=yes -o ConnectTimeout=6 -o StrictHostKeyChecking=accept-new)
if [[ -n "$SSH_KEY" ]]; then
  SSH_BASE+=(-i "$SSH_KEY")
fi
if [[ "$SSH_PORT" == "9922" ]]; then
  SSH_BASE+=(-o PubkeyAcceptedAlgorithms=+ssh-rsa -o HostKeyAlgorithms=+ssh-rsa)
fi
SSH_OPTS=("${SSH_BASE[@]}" -p "$SSH_PORT")
SCP_OPTS=("${SSH_BASE[@]}" -P "$SSH_PORT")

REMOTE_IPK="/tmp/${APP_ID}_${APP_VERSION}.ipk"
echo "Uploading to ${SSH_USER}@${TV_IP}:${SSH_PORT}..."
scp -O "${SCP_OPTS[@]}" "$IPK_PATH" "${SSH_USER}@${TV_IP}:${REMOTE_IPK}"

echo "Installing ${APP_ID} v${APP_VERSION}..."
ssh "${SSH_OPTS[@]}" "${SSH_USER}@${TV_IP}" bash -s -- "$APP_ID" "$REMOTE_IPK" "${IPK_SHA256:-}" <<'REMOTE_EOF'
set -euo pipefail
APP_ID="$1"
REMOTE_IPK="$2"
EXPECTED_SHA256="${3:-}"
if [[ -n "$EXPECTED_SHA256" ]] && command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA256="$(sha256sum "$REMOTE_IPK" | awk '{print $1}')"
  if [[ "$ACTUAL_SHA256" != "$EXPECTED_SHA256" ]]; then
    rm -f "$REMOTE_IPK"
    echo "Error: uploaded IPK SHA-256 mismatch on TV ($ACTUAL_SHA256 != $EXPECTED_SHA256)" >&2
    exit 1
  fi
fi
# Close any running instance BEFORE replacing files / rescanning so `handlesRelaunch: true`
# does not keep serving stale JS/CSS/Wasm from an old WebAppMgr renderer in memory.
# Always bind stdin to /dev/null because `luna-send` can consume stdin inside `bash -s`.
if command -v luna-send >/dev/null 2>&1; then
  luna-send -n 1 luna://com.webos.applicationManager/closeByAppId "{\"id\":\"${APP_ID}\"}" </dev/null >/dev/null 2>&1 || true
fi
for _ in 1 2 3 4 5 6 7 8; do
  still_running=0
  for f in /proc/[0-9]*/cmdline; do
    cmdline="$({ cat "$f" 2>/dev/null || true; } | tr '\0' ' ')"
    case "$cmdline" in
      *WebAppMgr*"app-id=${APP_ID}"*) still_running=1; break ;;
    esac
  done
  if [[ "$still_running" -eq 0 ]]; then
    break
  fi
  sleep 0.5
done
if [[ "$(id -u)" -eq 0 ]]; then
  # Root SSH: unpack atomically into /media/developer/apps and rescan (avoids async
  # appInstallService lock races with the immediate launch below).
  APP_DEST="/media/developer/apps/usr/palm/applications/${APP_ID}"
  TMP_DIR="$(mktemp -d)"
  (cd "$TMP_DIR" && ar x "$REMOTE_IPK" data.tar.gz && tar -xzf data.tar.gz)
  rm -rf "$APP_DEST"
  mkdir -p "$(dirname "$APP_DEST")"
  cp -a "$TMP_DIR/usr/palm/applications/${APP_ID}" "$APP_DEST"
  rm -rf "$TMP_DIR"
  luna-send -n 1 luna://com.webos.applicationManager/rescan '{}' </dev/null >/dev/null 2>&1 || true
elif command -v luna-send >/dev/null 2>&1; then
  luna-send -n 1 luna://com.webos.appInstallService/dev/install "{\"id\":\"${APP_ID}\",\"ipkUrl\":\"${REMOTE_IPK}\",\"subscribe\":false}" </dev/null || true
fi
rm -f "$REMOTE_IPK"
REMOTE_EOF

if [[ "$NO_LAUNCH" -eq 0 ]]; then
  echo "Launching ${APP_ID}..."
  LAUNCH_OUT=""
  for attempt in 1 2 3 4 5; do
    LAUNCH_OUT="$(ssh "${SSH_OPTS[@]}" "${SSH_USER}@${TV_IP}" "luna-send -n 1 luna://com.webos.applicationManager/launch '{\"id\":\"${APP_ID}\"}' </dev/null")"
    if python3 -c 'import json,sys; d=json.loads(sys.argv[1]); sys.exit(0 if d.get("returnValue") else 1)' "$LAUNCH_OUT" 2>/dev/null; then
      break
    fi
    if [[ "$LAUNCH_OUT" == *"locked"* && "$attempt" -lt 5 ]]; then
      sleep 1
      continue
    fi
    break
  done
  echo "$LAUNCH_OUT"
  python3 -c 'import json,sys; d=json.loads(sys.argv[1]); sys.exit(0 if d.get("returnValue") else 1)' "$LAUNCH_OUT"
fi
echo "Done: ${APP_ID} v${APP_VERSION} installed on ${TV_IP}"
