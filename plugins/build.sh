#!/usr/bin/env bash
# Build Velvet provider plugins from MoonBit source into WebAssembly Components
# targeting wit/velvet-provider.wit.
#
# Pipeline per plugin (all generated code lives in plugins/_build/, gitignored):
#   1. wit-bindgen moonbit      -> fresh guest bindings for the plugin's world
#   2. copy plugins/common + plugins/<name>/*.mbt into the generated export package
#   3. moon build --target wasm -> core module (UTF-16 strings, MoonBit GC)
#   4. wasm-tools component embed --encoding utf16 + component new
#   5. wasm-tools validate      -> plugins/dist/<name>.component.wasm
#
# Usage: ./plugins/build.sh [--prod-only] [--force] [plugin ...]
#        Default builds all shipping plugins + test fixtures (for cargo test).
#        Pass --prod-only (or explicit plugin names) to skip test fixtures.
# Env:   VELVET_PLUGIN_DIST    output dir for provider plugins (default plugins/dist)
#        VELVET_PLUGIN_PROFILE release|debug (default release)
#        VELVET_PLUGIN_JOBS    parallel build jobs (default 4)
set -euo pipefail

export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WIT="$(cd "$ROOT/../wit" && pwd)"
STAGE="$ROOT/_build"
DIST="${VELVET_PLUGIN_DIST:-$ROOT/dist}"
TEST_DIST="$ROOT/dist-test"
PROFILE="${VELVET_PLUGIN_PROFILE:-release}"
JOBS="${VELVET_PLUGIN_JOBS:-4}"
PROJECT="velvet/plugin"

PROD_ONLY=0
FORCE=0
want=()
for arg in "$@"; do
  case "$arg" in
    --prod-only) PROD_ONLY=1 ;;
    --force) FORCE=1 ;;
    -h|--help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *) want+=("$arg") ;;
  esac
done

# name : source dir (relative to plugins/) : world : output dir : kind (prod|fixture)
PLUGINS=(
  "tmdb:tmdb:catalog-plugin:$DIST:prod"
  "trakt:trakt:catalog-plugin:$DIST:prod"
  "torrentio:torrentio:scraper-plugin:$DIST:prod"
  "comet:comet:scraper-plugin:$DIST:prod"
  "torz:torz:scraper-plugin:$DIST:prod"
  "premiumize:premiumize:debrid-plugin:$DIST:prod"
  "realdebrid:realdebrid:debrid-plugin:$DIST:prod"
  # Hostile sandbox probe used only by crates/velvet-plugins tests.
  "sandbox-probe:fixtures/sandbox-probe:scraper-plugin:$TEST_DIST:fixture"
  # CPU-spinning scraper used to prove epoch preemption + scrape timeouts.
  "spin:fixtures/spin:scraper-plugin:$TEST_DIST:fixture"
)

for tool in moon wit-bindgen wasm-tools; do
  command -v "$tool" >/dev/null 2>&1 || { echo "error: '$tool' not found in PATH" >&2; exit 1; }
done

sha256_stream() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | awk '{print $1}'
  else
    shasum -a 256 | awk '{print $1}'
  fi
}

TOOLCHAIN_FINGERPRINT="$(
  {
    moon version 2>/dev/null || true
    wit-bindgen --version 2>/dev/null || true
    wasm-tools --version 2>/dev/null || true
    printf '%s\n' "$PROFILE"
  } | sha256_stream
)"

export_iface() {
  case "$1" in
    catalog-plugin) echo catalog-provider ;;
    scraper-plugin) echo scraper-provider ;;
    debrid-plugin) echo debrid-provider ;;
    *) echo "unknown world $1" >&2; exit 1 ;;
  esac
}

input_fingerprint() {
  local src="$1" world="$2"
  {
    printf '%s:%s\n' "$TOOLCHAIN_FINGERPRINT" "$world"
    LC_ALL=C find "$WIT" "$ROOT/common" "$src" -type f | LC_ALL=C sort | while read -r f; do
      printf '%s\n' "${f#"$ROOT/../"}"
      sha256_stream <"$f"
    done
  } | sha256_stream
}

build_one() {
  local name="$1" src="$ROOT/$2" world="$3" out="$4"
  local iface stage pkgdir core log out_wasm hash_file fp
  iface="$(export_iface "$world")"
  stage="$STAGE/$name"
  log="$stage.log"
  out_wasm="$out/$name.component.wasm"
  hash_file="$STAGE/$name.sha256"

  mkdir -p "$out"
  fp="$(input_fingerprint "$src" "$world")"
  if [[ "$FORCE" == 0 && -s "$out_wasm" && -f "$hash_file" ]] && [[ "$(cat "$hash_file")" == "$fp" ]]; then
    printf '  %-14s %-15s %7s bytes -> %s (cached)\n' "$name" "$world" \
      "$(wc -c <"$out_wasm" | tr -d ' ')" "${out#"$ROOT/"}/$name.component.wasm"
    return 0
  fi

  rm -rf "$stage"
  mkdir -p "$stage"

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
  wasm-tools component new "$stage/embed.wasm" -o "$out_wasm.tmp.$$"
  wasm-tools validate "$out_wasm.tmp.$$"
  mv "$out_wasm.tmp.$$" "$out_wasm"
  printf '%s\n' "$fp" >"$hash_file"
  printf '  %-14s %-15s %7s bytes -> %s\n' "$name" "$world" \
    "$(wc -c <"$out_wasm" | tr -d ' ')" "${out#"$ROOT/"}/$name.component.wasm"
}

selected() {
  local name="$1" kind="$2"
  if [[ ${#want[@]} -eq 0 ]]; then
    [[ "$PROD_ONLY" == 1 && "$kind" == "fixture" ]] && return 1
    return 0
  fi
  local n
  for n in "${want[@]}"; do [[ "$n" == "$name" ]] && return 0; done
  return 1
}

echo "Building Velvet MoonBit provider components ($PROFILE, jobs=$JOBS)"
mkdir -p "$STAGE"

pids=()
names=()
active=0
failed=0
for entry in "${PLUGINS[@]}"; do
  IFS=: read -r name src world out kind <<<"$entry"
  selected "$name" "$kind" || continue
  build_one "$name" "$src" "$world" "$out" &
  pids+=("$!")
  names+=("$name")
  active=$((active + 1))
  if (( active >= JOBS )); then
    wait "${pids[0]}" || failed=1
    pids=("${pids[@]:1}")
    names=("${names[@]:1}")
    active=$((active - 1))
  fi
done

for idx in "${!pids[@]}"; do
  wait "${pids[$idx]}" || {
    echo "error: plugin build failed for ${names[$idx]}" >&2
    failed=1
  }
done

[[ "$failed" == 0 ]] || exit 1
echo "Done."
