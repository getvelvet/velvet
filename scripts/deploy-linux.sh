#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "Usage: $0 [--skip-tests] <ssh-host>" >&2
  echo "   or: VELVET_DEPLOY_HOST=user@host $0 [--skip-tests]" >&2
}

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SKIP_TESTS=0
REMOTE_HOST=""
for arg in "$@"; do
  case "$arg" in
    -h|--help)
      usage
      exit 0
      ;;
    --skip-tests)
      SKIP_TESTS=1
      ;;
    -*)
      echo "error: unknown flag: $arg" >&2
      usage
      exit 2
      ;;
    *)
      if [ -n "$REMOTE_HOST" ]; then
        echo "error: unexpected extra argument: $arg" >&2
        usage
        exit 2
      fi
      REMOTE_HOST="$arg"
      ;;
  esac
done

REMOTE_HOST="${REMOTE_HOST:-${VELVET_DEPLOY_HOST:-}}"
PLUGIN_DIST="${VELVET_PLUGIN_DIST:-$ROOT/plugins/dist}"
STAGE_REL=".local/share/velvet/.deploy-$$"

if [ -z "$REMOTE_HOST" ] || [[ "$REMOTE_HOST" == -* ]]; then
  usage
  exit 2
fi

if [ "$SKIP_TESTS" -eq 0 ]; then
  echo "==> Running fast velvet-brain tests before deploy (pass --skip-tests to bypass)..."
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 cargo test -p velvet-brain --lib)
fi

echo "==> Building release velvet-brain + shipping MoonBit plugins locally..."
(cd "$ROOT" && cargo build --release -p velvet-brain)
if [ -x "$ROOT/plugins/build.sh" ]; then
  (cd "$ROOT" && VELVET_PLUGIN_DIST="$PLUGIN_DIST" ./plugins/build.sh --prod-only)
fi

echo "==> Syncing binary, WIT plugins, and web-remote to $REMOTE_HOST..."
shopt -s nullglob
plugins=("$PLUGIN_DIST"/*.component.wasm)
web_assets=()
for entry in "$ROOT"/web-remote/*; do
  case "$(basename -- "$entry")" in
    *.test.*) continue ;;
  esac
  web_assets+=("$entry")
done
shopt -u nullglob

if [ "${#plugins[@]}" -eq 0 ]; then
  echo "error: no built plugins found in $PLUGIN_DIST" >&2
  exit 1
fi
if [ "${#web_assets[@]}" -eq 0 ]; then
  echo "error: no web-remote assets found in $ROOT/web-remote" >&2
  exit 1
fi

cleanup() {
  ssh -- "$REMOTE_HOST" sh -eu -s -- "$STAGE_REL" <<'EOF' >/dev/null 2>&1 || true
rm -rf -- "$HOME/$1"
EOF
}
trap cleanup EXIT

ssh -- "$REMOTE_HOST" sh -eu -s -- "$STAGE_REL" <<'EOF'
mkdir -p -- "$HOME/.local/bin" "$HOME/.config/velvet" "$HOME/.local/share/velvet" \
  "$HOME/.config/systemd/user" "$HOME/$1/plugins" "$HOME/$1/web-remote"
EOF

scp -- "$ROOT/target/release/velvet-brain" "$REMOTE_HOST:$STAGE_REL/velvet-brain"
scp -- "${plugins[@]}" "$REMOTE_HOST:$STAGE_REL/plugins/"
scp -r -- "${web_assets[@]}" "$REMOTE_HOST:$STAGE_REL/web-remote/"

ssh -- "$REMOTE_HOST" sh -eu -s -- "$STAGE_REL" <<'EOF'
stage="$HOME/$1"
share="$HOME/.local/share/velvet"
chmod +x -- "$stage/velvet-brain"
mkdir -p -- "$share/plugins"
# Replace only the built-in plugins staged here so user-installed companion
# provider-pack plugins in $share/plugins remain intact.
for f in "$stage"/plugins/*.component.wasm; do
  [ -f "$f" ] || continue
  mv -f -- "$f" "$share/plugins/$(basename -- "$f")"
done
find "$stage/web-remote" -type f -name '*.test.*' -delete
rm -rf -- "$share/web-remote.old"
if [ -d "$share/web-remote" ]; then
  mv -- "$share/web-remote" "$share/web-remote.old"
fi
mv -- "$stage/web-remote" "$share/web-remote"
mv -- "$stage/velvet-brain" "$HOME/.local/bin/velvet-brain"
rm -rf -- "$share/web-remote.old" "$stage"
EOF

trap - EXIT

echo "==> Done syncing to $REMOTE_HOST."
echo "    See docs/DEPLOY-LINUX.md to configure ~/.config/velvet/secrets.toml and start velvet-brain.service."
