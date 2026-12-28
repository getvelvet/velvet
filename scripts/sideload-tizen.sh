#!/usr/bin/env bash
# Package Velvet for Samsung Tizen TVs (`client-tv/web-shell/` + `client-tv/tizen/`), sign it with
# your own Samsung certificate, and install it over the network.
#
# A Samsung TV installs only packages whose distributor certificate lists its own device ID (DUID),
# so nobody can sign Velvet for you. Packing needs only Python; installing also needs Samsung's
# `tizen` and `sdb` tools and a certificate profile. client-tv/tizen/README.md walks through both.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STAGER="$ROOT_DIR/scripts/stage-web-tv.py"
OUT_WGT="$ROOT_DIR/client-tv/tizen/dist/velvet-tizen-unsigned.wgt"
APP_ID="getvelvet0.Velvet"

TV_IP="${VELVET_TIZEN_IP:-}"
PROFILE="${VELVET_TIZEN_PROFILE:-}"
WGT_ARG=""
VERSION=""
BUILD=0
PACK_ONLY=0
NO_LAUNCH=0

usage() {
  cat <<USAGE
Usage: $0 [--build] [--version X.Y.Z] --pack-only
       $0 [--build | --wgt PATH] --profile NAME --tv IP [--no-launch]

  --build        Rebuild the Wasm core first (needs Zig and Node).
  --pack-only    Write the unsigned package to client-tv/tizen/dist/ and stop.
                 With --wgt, check that package and stop.
  --wgt PATH     Use a prebuilt package, such as velvet-tizen-unsigned.wgt from GitHub Releases.
  --profile NAME Your certificate profile (\`tizen security-profiles list\`).
  --tv IP        The TV, in Developer Mode with this computer's address as its host.
USAGE
}

need_value() {
  if [[ -z "${2:-}" ]]; then
    echo "Error: $1 needs a value" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --tv) need_value "$@"; TV_IP="$2"; shift 2 ;;
    --profile) need_value "$@"; PROFILE="$2"; shift 2 ;;
    --wgt) need_value "$@"; WGT_ARG="$2"; shift 2 ;;
    --version) need_value "$@"; VERSION="$2"; shift 2 ;;
    --build) BUILD=1; shift ;;
    --pack-only) PACK_ONLY=1; shift ;;
    --no-launch) NO_LAUNCH=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown arg: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [[ -n "$WGT_ARG" && ( "$BUILD" -eq 1 || -n "$VERSION" ) ]]; then
  echo "Error: --wgt installs a package as is; drop --build and --version" >&2
  exit 2
fi
if [[ "$PACK_ONLY" -eq 0 && ( -z "$TV_IP" || -z "$PROFILE" ) ]]; then
  echo "Error: installing needs --tv IP and --profile NAME (or use --pack-only)" >&2
  exit 2
fi

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

if [[ "$BUILD" -eq 1 ]]; then
  (cd "$ROOT_DIR/client-tv/engine" && zig build wasm)
  python3 "$STAGER" --sync-core
  node --test "$ROOT_DIR/client-tv/webos/tests/core-and-captions.test.mjs"
fi

if [[ -n "$WGT_ARG" ]]; then
  WGT="$WGT_ARG"
else
  WGT="$OUT_WGT"
  PACK_ARGS=(--platform tizen --wgt "$WGT")
  [[ -z "$VERSION" ]] || PACK_ARGS+=(--version "$VERSION")
  python3 "$STAGER" "${PACK_ARGS[@]}"
fi
# Checks the package and unpacks it without any signature, ready to be signed.
python3 "$STAGER" --check-wgt "$WGT" --out "$STAGE_DIR/app"
echo "Package: $WGT ($(du -h "$WGT" | cut -f1), unsigned: it installs only once you sign it)"
if [[ "$PACK_ONLY" -eq 1 ]]; then
  exit 0
fi

for dir in "$HOME/tizen-studio/tools" "$HOME/tizen-studio/tools/ide/bin"; do
  [[ ! -d "$dir" ]] || PATH="$PATH:$dir"
done
for tool in tizen sdb; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Error: '$tool' not found. Install Tizen Studio's Web CLI and add its tools to PATH; see client-tv/tizen/README.md" >&2
    exit 1
  fi
done

mkdir "$STAGE_DIR/signed"
echo "Signing with profile '$PROFILE'..."
tizen package -t wgt -s "$PROFILE" -o "$STAGE_DIR/signed" -- "$STAGE_DIR/app"
SIGNED="$(find "$STAGE_DIR/signed" -maxdepth 1 -name '*.wgt' | head -n1)"
if [[ -z "$SIGNED" ]] || ! python3 -c 'import sys, zipfile; sys.exit(0 if {"author-signature.xml", "signature1.xml"} <= set(zipfile.ZipFile(sys.argv[1]).namelist()) else 1)' "$SIGNED"; then
  echo "Error: signing produced no signed package. Check the profile with: tizen security-profiles list" >&2
  exit 1
fi

SERIAL="$TV_IP:26101"
echo "Connecting to $SERIAL..."
sdb connect "$SERIAL"
if ! sdb devices | awk -v tv="$SERIAL" '$1 == tv && $2 == "device" { found = 1 } END { exit !found }'; then
  echo "Error: $SERIAL is not ready. Turn on Developer Mode, enter this computer's IP address there, and restart the TV." >&2
  exit 1
fi

echo "Installing $APP_ID..."
# The CLI reports some failed installs with exit code 0, so its words count too.
INSTALL_STATUS=0
INSTALL_OUT="$(tizen install -s "$SERIAL" -n "$(basename "$SIGNED")" -- "$STAGE_DIR/signed" 2>&1)" || INSTALL_STATUS=$?
echo "$INSTALL_OUT"
if [[ "$INSTALL_STATUS" -ne 0 ]] || grep -qiE 'install failed|failed to install|\berror\b' <<<"$INSTALL_OUT"; then
  cat >&2 <<'HINT'
Error: the TV refused the package. Usual causes:
  - The distributor certificate does not list this TV's DUID, or is a Tizen one, not a Samsung one.
  - Velvet is installed with another author certificate. Remove it on the TV, then try again.
HINT
  exit 1
fi

if [[ "$NO_LAUNCH" -eq 0 ]]; then
  tizen run -s "$SERIAL" -p "$APP_ID"
fi
echo "Done: $APP_ID installed on $TV_IP"
