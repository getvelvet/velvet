#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo "Usage: $0 <ssh-host>" >&2
  echo "   or: VELVET_DEPLOY_HOST=user@host $0" >&2
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  usage
  exit 0
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REMOTE_HOST="${1:-${VELVET_DEPLOY_HOST:-}}"
PLUGIN_DIST="${VELVET_PLUGIN_DIST:-$ROOT/plugins/dist}"
STAGE_REL=".local/share/velvet/.deploy-$$"

if [ -z "$REMOTE_HOST" ] || [[ "$REMOTE_HOST" == -* ]]; then
  usage
  exit 2
fi

echo "==> Building release velvet-brain + MoonBit plugins locally..."
(cd "$ROOT" && cargo build --release -p velvet-brain)
if [ -x "$ROOT/plugins/build.sh" ]; then
  (cd "$ROOT" && VELVET_PLUGIN_DIST="$PLUGIN_DIST" ./plugins/build.sh)
fi

echo "==> Syncing binary, WIT plugins, and web-remote to $REMOTE_HOST..."
shopt -s nullglob
plugins=("$PLUGIN_DIST"/*.component.wasm)
web_assets=("$ROOT"/web-remote/*)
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
rm -rf -- "$share/plugins.old" "$share/web-remote.old"
if [ -d "$share/plugins" ]; then
  mv -- "$share/plugins" "$share/plugins.old"
fi
if [ -d "$share/web-remote" ]; then
  mv -- "$share/web-remote" "$share/web-remote.old"
fi
mv -- "$stage/plugins" "$share/plugins"
mv -- "$stage/web-remote" "$share/web-remote"
mv -- "$stage/velvet-brain" "$HOME/.local/bin/velvet-brain"
rm -rf -- "$share/plugins.old" "$share/web-remote.old" "$stage"
EOF

trap - EXIT

echo "==> Done syncing to $REMOTE_HOST."
echo "    See docs/DEPLOY-LINUX.md to configure ~/.config/velvet/secrets.toml and start velvet-brain.service."
