#!/usr/bin/env bash
# Local tiered verification runner for Velvet.
#
# Usage:
#   ./scripts/verify.sh --tier1   Fast per-change/PR checks (contracts, site, Clippy,
#                                 fast Rust/CLI/MCP, GL-free Zig, pure-JVM Android)
#   ./scripts/verify.sh --tier2   Full pre-merge verification (includes MoonBit
#                                 plugin build + strict Wasm host tests,
#                                 full Android Robolectric, Android ABI + nm -D)
#   ./scripts/verify.sh --cross   Clippy for installed rustup targets (Windows GNU,
#                                 macOS arm64). Requires `zig` on PATH to
#                                 cross-compile turso/velvet-ranker C code.
#                                 Native CI covers Windows MSVC and runs OS tests.
#   ./scripts/verify.sh --provider-pack  Test against a companion provider-pack checkout
#                                        (uses VELVET_PROVIDER_PACK_DIR or ../provider-pack)
#   ./scripts/verify.sh --lane <contracts|rust|zig|site|android>  Run one tier 1 layer
#                                 (also accepts --lane=NAME; site includes web JS checks)
#   ./scripts/verify.sh --perf    Release-mode performance benchmark assertions
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"

setup_android_env() {
  local HOST_OS
  HOST_OS="$(uname -s)"
  if [ -z "${ANDROID_HOME:-}" ]; then
    if [ -n "${ANDROID_SDK_ROOT:-}" ]; then
      ANDROID_HOME="$ANDROID_SDK_ROOT"
    elif [ "$HOST_OS" = "Darwin" ]; then
      ANDROID_HOME="$HOME/Library/Android/sdk"
    else
      ANDROID_HOME="$HOME/Android/Sdk"
    fi
  fi
  export ANDROID_HOME

  if [ -z "${JAVA_HOME:-}" ]; then
    if [ "$HOST_OS" = "Darwin" ] && [ -x /usr/libexec/java_home ]; then
      JAVA_HOME="$(/usr/libexec/java_home -v 17 2>/dev/null || true)"
    fi
    if [ -z "${JAVA_HOME:-}" ] && ! java -version 2>&1 | grep -Eq 'version "17(\.|")'; then
      if command -v mise >/dev/null 2>&1; then
        JAVA_HOME="$(mise where java@temurin-17 2>/dev/null || mise where java@17 2>/dev/null || mise where java 2>/dev/null || true)"
      fi
    fi
  fi
  if [ -n "${JAVA_HOME:-}" ]; then
    export JAVA_HOME
    export PATH="$JAVA_HOME/bin:$PATH"
  fi
}

check_rust_version() {
  local pinned local_ver
  pinned="$(sed -n 's/^[[:space:]]*RUST_VERSION:[[:space:]]*"\([^"]*\)".*/\1/p' "$ROOT/.github/workflows/ci.yml" | head -n1)"
  local_ver="$(rustc --version 2>/dev/null | awk '{print $2}')"
  if [[ -n "$pinned" && -n "$local_ver" && "$local_ver" != "$pinned"* ]]; then
    echo "warn: local rustc is $local_ver (CI pins $pinned)" >&2
  fi
}

TIER="${1:---tier1}"

run_contracts() {
  echo "==> [contracts] Hygiene, shell/Python syntax, packaging tests, and cross-layer contracts"
  while IFS= read -r script; do
    bash -n "$ROOT/$script"
  done < <(git -C "$ROOT" ls-files '*.sh')
  python3 -m py_compile "$ROOT"/scripts/*.py "$ROOT"/packaging/*.py
  if [[ -f "$ROOT/scripts/test_tv_qa_matrix.py" ]]; then
    python3 "$ROOT/scripts/test_tv_qa_matrix.py"
  fi
  if [[ -d "$ROOT/packaging/tests" ]]; then
    (cd "$ROOT" && python3 -m unittest discover -s packaging/tests -p 'test_*.py')
  fi
  bash "$ROOT/scripts/check-hygiene.sh"
  if [[ -f "$ROOT/scripts/check-contracts.py" ]]; then
    python3 "$ROOT/scripts/check-contracts.py" "$@"
  fi
}

run_site() {
  echo "==> [site] Web remote, webOS shell syntax, and site tests"
  if ! command -v node >/dev/null 2>&1 || ! node -e '
    const [major, minor] = process.versions.node.split(".").map(Number);
    process.exit(major > 22 || (major === 22 && minor >= 18) ? 0 : 1);
  '; then
    echo "error: site verification requires Node.js >= 22.18. Install Node.js 22.18 or newer and rerun ./scripts/verify.sh --lane site." >&2
    return 1
  fi
  node --check "$ROOT/web-remote/app.js"
  if [[ -f "$ROOT/web-remote/app.test.mjs" ]]; then
    node --test "$ROOT/web-remote/app.test.mjs"
  fi
  for js in "$ROOT"/client-tv/webos/js/*.js "$ROOT"/site/public/assets/site.js; do
    [[ -f "$js" ]] && node --check "$js"
  done
  if [[ -d "$ROOT/site" ]]; then
    (
      cd "$ROOT/site"
      # npm's hidden lock describes only the installed platform subset.
      # Record the inputs to a successful ci separately, inside its output tree.
      local stamp=node_modules/.velvet-ci inputs npm_version
      npm_version="$(npm --version)"
      inputs="$(node -e '
        const fs = require("node:fs");
        const hash = require("node:crypto").createHash("sha256");
        hash.update(JSON.stringify([process.version, process.platform, process.arch, process.argv[1]]));
        for (const file of ["package.json", "package-lock.json", ".npmrc"]) {
          if (file === ".npmrc" && !fs.existsSync(file)) continue;
          hash.update(file).update(fs.readFileSync(file));
        }
        console.log(hash.digest("hex"));
      ' "$npm_version")"
      if [[ ! -f "$stamp" || "$(< "$stamp")" != "$inputs" ||
            ! -f node_modules/.package-lock.json || ! -x node_modules/.bin/tsc ||
            ! -x node_modules/.bin/wrangler || ! -f node_modules/@types/node/index.d.ts ]] ||
         ! npm ls --all --include=dev >/dev/null 2>&1; then
        rm -f "$stamp"
        npm ci --include=dev --prefer-offline --no-audit --no-fund
        printf '%s\n' "$inputs" > "$stamp"
      fi
      npm run typecheck
      npm test
    )
  fi
}

run_zig_tests() {
  echo "==> [zig] Core + text/UI unit tests and LG webOS Wasm32 core"
  (cd "$ROOT/client-tv/engine" && zig build test wasm --summary all)
  mkdir -p "$ROOT/client-tv/webos/wasm"
  cp "$ROOT/client-tv/engine/zig-out/web/velvet_core.wasm" "$ROOT/client-tv/webos/wasm/velvet_core.wasm"
  cp "$ROOT/client-tv/engine/zig-out/web/velvet_core_simd.wasm" "$ROOT/client-tv/webos/wasm/velvet_core_simd.wasm"
  cp "$ROOT/client-tv/engine/zig-out/web/abi_layout.js" "$ROOT/client-tv/webos/js/abi_layout.js"
  if command -v node >/dev/null 2>&1; then
    node --test "$ROOT"/client-tv/webos/tests/*.test.mjs
  else
    echo "error: node is required to run LG webOS tests" >&2
    return 1
  fi
}

run_cross_clippy() {
  if ! command -v rustup >/dev/null 2>&1; then
    echo "error: --cross requires rustup with cross-target stdlibs installed." >&2
    echo "  Install targets: rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin" >&2
    return 1
  fi
  local installed xcc="$ROOT/target/xcc"
  installed="$(rustup target list --installed)"
  mkdir -p "$xcc"
  if command -v zig >/dev/null 2>&1; then
    cat > "$xcc/win-cc" <<'WRAP'
#!/bin/sh
first=1
for a in "$@"; do
  if [ "$first" = 1 ]; then
    set --
    first=0
  fi
  case "$a" in
    --target=x86_64-pc-windows-gnu) continue ;;
  esac
  set -- "$@" "$a"
done
exec zig cc -target x86_64-windows-gnu "$@"
WRAP
    printf '#!/bin/sh\nexec zig cc -target aarch64-macos-none "$@"\n' > "$xcc/mac-arm-cc"
    printf '#!/bin/sh\nexec zig ar "$@"\n' > "$xcc/zig-ar"
    chmod +x "$xcc/win-cc" "$xcc/mac-arm-cc" "$xcc/zig-ar"
  fi
  local ran=0
  if grep -qx "x86_64-pc-windows-gnu" <<<"$installed"; then
    echo "==> [cross] Clippy for x86_64-pc-windows-gnu"
    (
      cd "$ROOT"
      if command -v zig >/dev/null 2>&1; then
        export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-$xcc/win-cc}"
        # The native macOS archiver cannot index Windows COFF objects.
        if [[ "$(uname -s)" == Darwin && -z "${AR_x86_64_pc_windows_gnu:-${TARGET_AR:-${AR:-}}}" ]]; then
          export AR_x86_64_pc_windows_gnu="$xcc/zig-ar"
        fi
      fi
      # Turso runs an unprefixed windres for the Windows version resource.
      # Keep the adapter local to this target and preserve the LLVM driver name.
      if ! command -v windres >/dev/null 2>&1; then
        VELVET_WINDRES="$(python3 "$ROOT/scripts/ndk_tools.py")"
        export VELVET_WINDRES
        mkdir -p "$xcc/win-tools"
        printf '#!/bin/sh\nexec "$VELVET_WINDRES" --target=pe-x86-64 "$@"\n' > "$xcc/win-tools/windres"
        chmod +x "$xcc/win-tools/windres"
        export PATH="$xcc/win-tools:$PATH"
      fi
      cargo clippy --locked --target x86_64-pc-windows-gnu \
        -p velvet-brain -p velvet-db -p velvet-mcp -p velvet-plugins -p velvet-ranker --all-targets -- -D warnings
    )
    ran=1
  else
    echo "warn: x86_64-pc-windows-gnu target not installed (rustup target add x86_64-pc-windows-gnu)" >&2
  fi
  if grep -qx "aarch64-apple-darwin" <<<"$installed"; then
    echo "==> [cross] Clippy for aarch64-apple-darwin"
    (
      cd "$ROOT"
      # Native Apple Clang accepts cc-rs's arm64-apple-macosx target.
      if [[ "$(uname -s)" != Darwin ]] && command -v zig >/dev/null 2>&1; then
        export CC_aarch64_apple_darwin="${CC_aarch64_apple_darwin:-$xcc/mac-arm-cc}"
      fi
      cargo clippy --locked --target aarch64-apple-darwin \
        -p velvet-brain -p velvet-mcp -p velvet-artwork --all-targets -- -D warnings
    )
    ran=1
  else
    echo "warn: aarch64-apple-darwin target not installed (rustup target add aarch64-apple-darwin)" >&2
  fi
  if [[ "$ran" == 0 ]]; then
    echo "error: no cross targets installed; run rustup target add x86_64-pc-windows-gnu aarch64-apple-darwin" >&2
    return 1
  fi
}

run_rust_tests() {
  check_rust_version
  echo "==> [rust] Format check, workspace Clippy, and fast unit, CLI, and MCP tests (skipping compiled Wasm components)"
  (cd "$ROOT" && cargo fmt --all -- --check)
  (cd "$ROOT" && cargo clippy --workspace --all-targets --locked -- -D warnings)
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 cargo test --workspace --locked --lib)
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 cargo test --locked -p velvet-mcp --tests)
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 cargo test --locked -p velvet-brain --test cli -- --test-threads=2)
}

run_android_tests() {
  setup_android_env
  echo "==> [android] Pure-JVM Kotlin unit tests (auto-discovered, no Robolectric)"
  local test_dir="$ROOT/client-tv/android/app/src/test/java/tv/getvelvet"
  local test_args=()
  local f cls
  for f in "$test_dir"/*Test.kt; do
    [[ -f "$f" ]] || continue
    grep -q 'RobolectricTestRunner' "$f" && continue
    cls="$(basename "$f" .kt)"
    test_args+=(--tests "tv.getvelvet.$cls")
  done
  if [[ ${#test_args[@]} -eq 0 ]]; then
    echo "error: no pure-JVM Kotlin test classes discovered under $test_dir" >&2
    return 1
  fi
  (
    cd "$ROOT/client-tv/android"
    ./gradlew --no-daemon testDebugUnitTest "${test_args[@]}"
  )
}

run_tier1() {
  local t0
  t0="$(date +%s)"
  run_contracts
  run_site
  run_rust_tests
  run_zig_tests
  run_android_tests
  echo "==> Tier 1 passed in $(( $(date +%s) - t0 ))s"
}

run_tier2() {
  local t0
  t0="$(date +%s)"
  check_rust_version

  # Run fast checks first so contract, hygiene, web-remote, and site issues fail fast.
  run_contracts
  run_site

  echo "==> [plugins] Building core MoonBit components + test fixtures"
  (cd "$ROOT" && ./plugins/build.sh)

  echo "==> [rust] Format check, full workspace Clippy, and strict tests (Wasm plugins + CLI + MCP)"
  (cd "$ROOT" && cargo fmt --all -- --check)
  (cd "$ROOT" && cargo clippy --workspace --all-targets --locked -- -D warnings)
  (cd "$ROOT" && VELVET_REQUIRE_PLUGINS=1 cargo test --workspace --locked)

  run_zig_tests

  if [[ "$(uname -s)" == "Linux" ]]; then
    echo "==> [zig] Compiling headless EGL simulator"
    (cd "$ROOT/client-tv/engine" && zig build)
  fi

  setup_android_env
  echo "==> [zig] Cross-compiling Android ABIs (armv7 + arm64)"
  (cd "$ROOT/client-tv/engine" && zig build android-armv7 android-arm64)
  python3 "$ROOT/scripts/check-contracts.py" --so-only \
    --so "$ROOT/client-tv/engine/zig-out/android-armv7/libvelvet_engine.so" \
    --so "$ROOT/client-tv/engine/zig-out/android-arm64/libvelvet_engine.so"

  echo "==> [android] Full unit + Robolectric suite, release assemble, and lint"
  (cd "$ROOT/client-tv/android" && ./gradlew --no-daemon testDebugUnitTest assembleRelease lintRelease)

  echo "==> Tier 2 passed in $(( $(date +%s) - t0 ))s"
}

run_provider_pack() (
  cd "$ROOT"
  local pack_dist=""
  if [[ -n "${VELVET_PROVIDER_PACK_DIR:-}" ]]; then
    pack_dist="$VELVET_PROVIDER_PACK_DIR"
  elif [[ -d "$ROOT/../provider-pack" ]]; then
    (
      cd "$ROOT/../provider-pack"
      ./build.sh
      ./package.sh
    )
    pack_dist="$ROOT/../provider-pack/dist"
  else
    echo "error: set VELVET_PROVIDER_PACK_DIR=/path/to/provider-pack/dist or clone https://github.com/getvelvet/provider-pack next to this repo" >&2
    exit 1
  fi
  ./plugins/build.sh
  export VELVET_PROVIDER_PACK_DIR="$pack_dist"
  export VELVET_REQUIRE_PLUGINS=1 VELVET_REQUIRE_PROVIDER_PACK=1
  cargo test --locked -p velvet-plugins
  cargo test --locked -p velvet-brain --tests
)

run_perf() {
  echo "==> [perf] Release-mode latency gates"
  # Keep unrelated test fixtures off the CPU while a latency gate is timing.
  (cd "$ROOT" && RUST_TEST_THREADS="${RUST_TEST_THREADS:-1}" VELVET_SKIP_PLUGINS=1 VELVET_PERF_GATES=1 \
    cargo test --release --locked --lib -p velvet-db -p velvet-ranker -p velvet-artwork -p velvet-brain -- --nocapture)
}

run_lane() {
  case "$1" in
    contracts) run_contracts ;;
    rust) run_rust_tests ;;
    zig) run_zig_tests ;;
    site) run_site ;;
    android) run_android_tests ;;
    *) echo "Expected --lane <contracts|rust|zig|site|android>" >&2; return 2 ;;
  esac
}

case "$TIER" in
  --lane)
    [[ $# -eq 2 ]] || { echo "Expected: $0 --lane <contracts|rust|zig|site|android>" >&2; exit 2; }
    run_lane "$2"
    ;;
  --lane=*)
    [[ $# -eq 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_lane "${TIER#--lane=}"
    ;;
  --tier1)
    [[ $# -le 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_tier1
    ;;
  --tier2)
    [[ $# -eq 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_tier2
    ;;
  --cross)
    [[ $# -eq 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_cross_clippy
    ;;
  --provider-pack)
    [[ $# -eq 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_provider_pack
    ;;
  --perf)
    [[ $# -eq 1 ]] || { echo "Unexpected extra argument: $2" >&2; exit 2; }
    run_perf
    ;;
  -h|--help)
    sed -n '2,/^set -/ { /^set -/!p; }' "$0"
    ;;
  *)
    echo "Unknown option: $TIER (expected --lane, --tier1, --tier2, --cross, --provider-pack, or --perf)" >&2
    exit 2
    ;;
esac
