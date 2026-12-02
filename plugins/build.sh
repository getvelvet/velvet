#!/usr/bin/env bash
# Build Velvet provider plugins from MoonBit source into WebAssembly Components
# targeting either provider ABI:
#   v1 = wit/velvet-provider.wit    (velvet:provider@0.1.0, frozen)
#   v2 = wit/velvet-provider-v2.wit (velvet:provider@0.2.0)
#
# Pipeline per plugin (all generated code lives in plugins/_build/, gitignored):
#   1. wit-bindgen moonbit      -> fresh guest bindings for the plugin's world
#   2. copy plugins/common/*.mbt + plugins/common/<abi>/*.mbt (the ABI-bound
#      HTTP/Stremio shims) and plugins/<name>/*.mbt into the generated package
#   3. moon build --target wasm -> core module (UTF-16 strings, MoonBit GC)
#   4. wasm-tools component embed --encoding utf16 + component new
#   5. wasm-tools validate      -> plugins/dist/<name>.component.wasm
#   6. size budget check (VELVET_WASM_BUDGET_<NAME> bytes overrides the default)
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
WIT_DIR="$(cd "$ROOT/../wit" && pwd)"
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
      sed -n '2,23p' "$0"
      exit 0
      ;;
    *) want+=("$arg") ;;
  esac
done

# name : source dir (relative to plugins/) : world : output dir : kind (prod|fixture) : abi (v1|v2)
PLUGINS=(
  "tmdb:tmdb:catalog-plugin:$DIST:prod:v1"
  "trakt:trakt:catalog-plugin:$DIST:prod:v1"
  "torrentio:torrentio:scraper-plugin:$DIST:prod:v1"
  "comet:comet:scraper-plugin:$DIST:prod:v1"
  "torz:torz:scraper-plugin:$DIST:prod:v1"
  "premiumize:premiumize:debrid-plugin:$DIST:prod:v2"
  "realdebrid:realdebrid:debrid-plugin:$DIST:prod:v2"
  "torbox:torbox:debrid-plugin:$DIST:prod:v2"
  "anilist:anilist:evidence-plugin:$DIST:prod:v2"
  "seadex:seadex:scraper-plugin:$DIST:prod:v2"
  "nyaa:nyaa:scraper-plugin:$DIST:prod:v2"
  # Hostile sandbox probe used only by crates/velvet-plugins tests.
  "sandbox-probe:fixtures/sandbox-probe:scraper-plugin:$TEST_DIST:fixture:v1"
  # CPU-spinning scraper used to prove epoch preemption + scrape timeouts.
  "spin:fixtures/spin:scraper-plugin:$TEST_DIST:fixture:v1"
  # The frozen v1 debrid builds: prove 0.1.0 debrid components keep working.
  "realdebrid-v1:realdebrid/v1:debrid-plugin:$TEST_DIST:fixture:v1"
  "premiumize-v1:premiumize/v1:debrid-plugin:$TEST_DIST:fixture:v1"
  # Deterministic v2 fixtures: evidence pages/cursors/ETags, v2 scrape keys and
  # coordinates, and a debrid guest that tries to mutate the account in
  # read-only calls.
  "evidence-v2:fixtures/evidence-v2:evidence-plugin:$TEST_DIST:fixture:v2"
  "scraper-v2:fixtures/scraper-v2:scraper-plugin:$TEST_DIST:fixture:v2"
  "debrid-v2-probe:fixtures/debrid-v2-probe:debrid-plugin:$TEST_DIST:fixture:v2"
)

# Component size budgets in bytes (VELVET_WASM_BUDGET_<NAME> overrides).
# Measured for Foundation 3B (docs/WIT-V2-AND-LENSES.md, "Measurements"):
# the v2 ABI with v1-equivalent features stays within ~10% of the v1
# baselines (RD 110,785 B, PM 107,631 B); Real-Debrid's typed account
# hashes, inspect and account-ref fast path add ~10 KB on top, so its
# budget is that measured size plus ~1% headroom.
default_budget() {
  case "$1" in
    realdebrid) echo 133000 ;;
    premiumize) echo 118600 ;;
    torbox) echo 134000 ;;
    *) echo 262144 ;;
  esac
}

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
  case "$2:$1" in
    v1:catalog-plugin) echo catalog-provider ;;
    v2:evidence-plugin) echo evidence-provider ;;
    v1:scraper-plugin | v2:scraper-plugin) echo scraper-provider ;;
    v1:debrid-plugin | v2:debrid-plugin) echo debrid-provider ;;
    *) echo "unknown world $1 for abi $2" >&2; exit 1 ;;
  esac
}

wit_file() {
  case "$1" in
    v1) echo "$WIT_DIR/velvet-provider.wit" ;;
    v2) echo "$WIT_DIR/velvet-provider-v2.wit" ;;
    *) echo "unknown abi $1" >&2; exit 1 ;;
  esac
}

# Inputs of one build: toolchain, world, the ABI's WIT file, the ABI-neutral
# common files, the ABI's shims, and the plugin's own top-level sources.
input_fingerprint() {
  local src="$1" world="$2" abi="$3" wit="$4"
  {
    printf '%s:%s:%s\n' "$TOOLCHAIN_FINGERPRINT" "$world" "$abi"
    {
      printf '%s\n' "$wit"
      LC_ALL=C find "$ROOT/common" -maxdepth 1 -type f
      LC_ALL=C find "$ROOT/common/$abi" "$src" -maxdepth 1 -type f -name '*.mbt'
    } | LC_ALL=C sort | while read -r f; do
      printf '%s\n' "${f#"$ROOT/../"}"
      sha256_stream <"$f"
    done
  } | sha256_stream
}

check_budget() {
  local name="$1" bytes="$2" var budget
  var="VELVET_WASM_BUDGET_$(printf '%s' "$name" | tr '[:lower:]-' '[:upper:]_')"
  budget="${!var:-$(default_budget "$name")}"
  if (( bytes > budget )); then
    echo "error: $name.component.wasm is $bytes bytes, over its $budget-byte budget ($var)" >&2
    return 1
  fi
}

build_one() {
  local name="$1" src="$ROOT/$2" world="$3" out="$4" abi="$5"
  local iface wit stage pkgdir core log out_wasm hash_file fp bytes
  iface="$(export_iface "$world" "$abi")"
  wit="$(wit_file "$abi")"
  stage="$STAGE/$name"
  log="$stage.log"
  out_wasm="$out/$name.component.wasm"
  hash_file="$STAGE/$name.sha256"

  mkdir -p "$out"
  fp="$(input_fingerprint "$src" "$world" "$abi" "$wit")"
  if [[ "$FORCE" == 0 && -s "$out_wasm" && -f "$hash_file" ]] && [[ "$(cat "$hash_file")" == "$fp" ]]; then
    bytes="$(wc -c <"$out_wasm" | tr -d ' ')"
    printf '  %-15s %-2s %-16s %7s bytes -> %s (cached)\n' "$name" "$abi" "$world" \
      "$bytes" "${out#"$ROOT/"}/$name.component.wasm"
    check_budget "$name" "$bytes"
    return 0
  fi

  rm -rf "$stage"
  mkdir -p "$stage"

  wit-bindgen moonbit "$wit" -w "$world" --project-name "$PROJECT" --out-dir "$stage" >"$log" 2>&1

  # One flat `common` package: the ABI-neutral helpers plus this ABI's shims.
  mkdir -p "$stage/common"
  cp "$ROOT/common/moon.pkg" "$ROOT"/common/*.mbt "$ROOT/common/$abi"/*.mbt "$stage/common/"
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

  wasm-tools component embed "$wit" "$core" -w "$world" --encoding utf16 -o "$stage/embed.wasm"
  wasm-tools component new "$stage/embed.wasm" -o "$out_wasm.tmp.$$"
  wasm-tools validate "$out_wasm.tmp.$$"
  mv "$out_wasm.tmp.$$" "$out_wasm"
  printf '%s\n' "$fp" >"$hash_file"
  bytes="$(wc -c <"$out_wasm" | tr -d ' ')"
  printf '  %-15s %-2s %-16s %7s bytes -> %s\n' "$name" "$abi" "$world" \
    "$bytes" "${out#"$ROOT/"}/$name.component.wasm"
  check_budget "$name" "$bytes"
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
  IFS=: read -r name src world out kind abi <<<"$entry"
  selected "$name" "$kind" || continue
  build_one "$name" "$src" "$world" "$out" "$abi" &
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
