#!/usr/bin/env bash
# Build every Velvet provider plugin from MoonBit source into a WebAssembly
# Component targeting wit/velvet-provider.wit.
#
# Pipeline per plugin (all generated code lives in plugins/_build/, gitignored):
#   1. wit-bindgen moonbit      -> fresh guest bindings for the plugin's world
#   2. copy plugins/common + plugins/<name>/*.mbt into the generated export package
#   3. moon build --target wasm -> core module (UTF-16 strings, MoonBit GC)
#   4. wasm-tools component embed --encoding utf16 + component new
#   5. wasm-tools validate      -> plugins/dist/<name>.component.wasm
#
# Usage: ./plugins/build.sh [plugin ...]     (default: all plugins + test fixtures)
# Env:   VELVET_PLUGIN_DIST   output dir for provider plugins (default plugins/dist)
#        VELVET_PLUGIN_PROFILE release|debug (default release)
set -euo pipefail

export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WIT="$(cd "$ROOT/../wit" && pwd)"
STAGE="$ROOT/_build"
DIST="${VELVET_PLUGIN_DIST:-$ROOT/dist}"
TEST_DIST="$ROOT/dist-test"
PROFILE="${VELVET_PLUGIN_PROFILE:-release}"
PROJECT="velvet/plugin"

# name -> source dir (relative to plugins/) : world : output dir
PLUGINS=(
  "tmdb:tmdb:catalog-plugin:$DIST"
  "trakt:trakt:catalog-plugin:$DIST"
  "torrentio:torrentio:scraper-plugin:$DIST"
  "comet:comet:scraper-plugin:$DIST"
  "torz:torz:scraper-plugin:$DIST"
  "premiumize:premiumize:debrid-plugin:$DIST"
  "realdebrid:realdebrid:debrid-plugin:$DIST"
  # Hostile sandbox probe used only by crates/velvet-plugins tests.
  "sandbox-probe:fixtures/sandbox-probe:scraper-plugin:$TEST_DIST"
  # CPU-spinning scraper used to prove epoch preemption + scrape timeouts.
  "spin:fixtures/spin:scraper-plugin:$TEST_DIST"
)

for tool in moon wit-bindgen wasm-tools; do
  command -v "$tool" >/dev/null 2>&1 || { echo "error: '$tool' not found in PATH" >&2; exit 1; }
done

export_iface() {
  case "$1" in
    catalog-plugin) echo catalog-provider ;;
    scraper-plugin) echo scraper-provider ;;
    debrid-plugin) echo debrid-provider ;;
    *) echo "unknown world $1" >&2; exit 1 ;;
  esac
}

build_one() {
  local name="$1" src="$ROOT/$2" world="$3" out="$4"
  local iface stage pkgdir core log
  iface="$(export_iface "$world")"
  stage="$STAGE/$name"
  log="$stage.log"
  rm -rf "$stage"
  mkdir -p "$stage" "$out"

  wit-bindgen moonbit "$WIT" -w "$world" --project-name "$PROJECT" --out-dir "$stage" >"$log" 2>&1

  cp -r "$ROOT/common" "$stage/common"
  pkgdir="$stage/gen/interface/velvet/provider/$iface"
  cp "$src"/*.mbt "$pkgdir/"
  cat >"$pkgdir/moon.pkg" <<EOF
import {
  "$PROJECT/interface/velvet/provider/types" @types,
  "$PROJECT/interface/velvet/provider/http" @http,
  "$PROJECT/common" @common,
  "moonbitlang/core/json" @json,
}

warnings = "-44-1-2"
EOF

  local flag="--release"
  [[ "$PROFILE" == "debug" ]] && flag="--debug"
  if ! (cd "$stage" && moon build --target wasm "$flag" >>"$log" 2>&1); then
    echo "error: moon build failed for $name (log: $log)" >&2
    grep -E -A12 '^(Error|error)' "$log" | head -80 >&2 || tail -60 "$log" >&2
    exit 1
  fi
  core="$stage/_build/wasm/$PROFILE/build/gen/gen.wasm"
  [[ -f "$core" ]] || { echo "error: core module missing for $name: $core" >&2; exit 1; }

  wasm-tools component embed "$WIT" "$core" -w "$world" --encoding utf16 -o "$stage/embed.wasm"
  wasm-tools component new "$stage/embed.wasm" -o "$out/$name.component.wasm"
  wasm-tools validate "$out/$name.component.wasm"
  printf '  %-14s %-15s %7s bytes -> %s\n' "$name" "$world" \
    "$(wc -c <"$out/$name.component.wasm" | tr -d ' ')" "${out#"$ROOT/"}/$name.component.wasm"
}

want=("$@")
selected() {
  [[ ${#want[@]} -eq 0 ]] && return 0
  local n
  for n in "${want[@]}"; do [[ "$n" == "$1" ]] && return 0; done
  return 1
}

echo "Building Velvet MoonBit provider components ($PROFILE)"
mkdir -p "$STAGE"
for entry in "${PLUGINS[@]}"; do
  IFS=: read -r name src world out <<<"$entry"
  selected "$name" || continue
  build_one "$name" "$src" "$world" "$out"
done
echo "Done."
