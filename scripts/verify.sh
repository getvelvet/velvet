#!/usr/bin/env bash
# Local tiered verification runner for Velvet.
#
# Usage:
#   ./scripts/verify.sh --tier1   Fast per-change/PR checks (pure JVM, GL-free Zig,
#                                 fast Rust, JS unit tests, contract/pin checks)
#   ./scripts/verify.sh --tier2   Full pre-merge verification (includes MoonBit
#                                 plugin build + strict Wasm host tests, CLI/MCP,
#                                 full Android Robolectric, Android ABI + nm -D)
#   ./scripts/verify.sh --provider-pack  Build and test the companion providers
#   ./scripts/verify.sh --perf    Release-mode performance benchmark assertions
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"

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

TIER="${1:---tier1}"

run_contracts_and_web() {
  echo "==> [contracts] Hygiene, shell syntax, web-remote JS, and cross-layer contracts"
  for script in plugins/{build,build-component}.sh \
                scripts/{build-all,deploy-linux,sideload-tv,verify,check-hygiene}.sh; do
    bash -n "$ROOT/$script"
  done
  if [[ -d "$ROOT/provider-pack" ]]; then
    for script in build build-component package; do
      bash -n "$ROOT/provider-pack/$script.sh"
    done
  fi
  bash "$ROOT/scripts/check-hygiene.sh"
  if [[ -f "$ROOT/scripts/check-contracts.py" ]]; then
    python3 "$ROOT/scripts/check-contracts.py" "$@"
  fi
  if command -v node >/dev/null 2>&1; then
    node --check "$ROOT/web-remote/app.js"
    if [[ -f "$ROOT/web-remote/app.test.mjs" ]]; then
      node --test "$ROOT/web-remote/app.test.mjs"
    fi
  else
    echo "warn: node not found; skipping web-remote JS tests" >&2
  fi
}

run_zig_tests() {
  echo "==> [zig] Core + text/UI unit tests"
  (cd "$ROOT/client-tv/engine" && zig build test --summary all)
}

run_tier1() {
  local t0
  t0="$(date +%s)"
  run_contracts_and_web

  echo "==> [rust] Fast workspace unit tests (skipping compiled Wasm components)"
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 cargo test --workspace --lib)

  run_zig_tests

  echo "==> [android] Pure-JVM Kotlin unit tests (no Robolectric)"
  (
    cd "$ROOT/client-tv/android"
    ./gradlew --no-daemon testDebugUnitTest \
      --tests 'dev.bread.velvet.ProtocolTest' \
      --tests 'dev.bread.velvet.ProtocolV2Test' \
      --tests 'dev.bread.velvet.ArtworkPlanV2Test' \
      --tests 'dev.bread.velvet.BrainIdentityTest' \
      --tests 'dev.bread.velvet.ResponseCacheTest' \
      --tests 'dev.bread.velvet.NavSoundTest' \
      --tests 'dev.bread.velvet.SelectPressTrackerTest' \
      --tests 'dev.bread.velvet.ProgressiveSeekTrackerTest' \
      --tests 'dev.bread.velvet.TrackCatalogTest' \
      --tests 'dev.bread.velvet.MkvChapterReaderTest' \
      --tests 'dev.bread.velvet.PlaybackSeriesQueueTest' \
      --tests 'dev.bread.velvet.DeviceProfilesTest' \
      --tests 'dev.bread.velvet.BrainDiscoveryTest' \
      --tests 'dev.bread.velvet.TelemetryProtocolTest' \
      --tests 'dev.bread.velvet.HealthReplyTest' \
      --tests 'dev.bread.velvet.ProvisioningParseTest' \
      --tests 'dev.bread.velvet.TextureQueueJvmTest' \
      --tests 'dev.bread.velvet.NetworkAndIdsJvmTest' \
      --tests 'dev.bread.velvet.EngineRenderPolicyTest' \
      --tests 'dev.bread.velvet.VolumeLevelingAudioProcessorTest'
  )

  echo "==> Tier 1 passed in $(( $(date +%s) - t0 ))s"
}

run_tier2() {
  local t0
  t0="$(date +%s)"

  echo "==> [plugins] Building core MoonBit components + test fixtures"
  (cd "$ROOT" && ./plugins/build.sh)

  echo "==> [rust] Full workspace tests (strict Wasm plugins + CLI + MCP)"
  (cd "$ROOT" && VELVET_REQUIRE_PLUGINS=1 cargo test --workspace)

  run_zig_tests

  echo "==> [zig] Cross-compiling Android ABIs (armv7 + arm64)"
  (cd "$ROOT/client-tv/engine" && zig build android-armv7 android-arm64)

  run_contracts_and_web \
    --so "$ROOT/client-tv/engine/zig-out/android-armv7/libvelvet_engine.so" \
    --so "$ROOT/client-tv/engine/zig-out/android-arm64/libvelvet_engine.so"

  echo "==> [android] Full unit + Robolectric suite"
  (cd "$ROOT/client-tv/android" && ./gradlew --no-daemon testDebugUnitTest)

  echo "==> Tier 2 passed in $(( $(date +%s) - t0 ))s"
}

run_provider_pack() (
  cd "$ROOT"
  ./plugins/build.sh
  ./provider-pack/build.sh
  ./provider-pack/package.sh
  export VELVET_REQUIRE_PLUGINS=1 VELVET_REQUIRE_PROVIDER_PACK=1
  cargo test -p velvet-plugins
  cargo test -p velvet-brain --tests
)

run_perf() {
  echo "==> [perf] Release-mode latency gates"
  (cd "$ROOT" && VELVET_SKIP_PLUGINS=1 VELVET_PERF_GATES=1 cargo test --release --workspace -- --nocapture)
}

case "$TIER" in
  --tier1) run_tier1 ;;
  --tier2) run_tier2 ;;
  --provider-pack) run_provider_pack ;;
  --perf)  run_perf ;;
  -h|--help)
    sed -n '2,12p' "$0"
    ;;
  *)
    echo "Unknown option: $TIER (expected --tier1, --tier2, --provider-pack, or --perf)" >&2
    exit 2
    ;;
esac
