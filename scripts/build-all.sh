#!/usr/bin/env bash
# Build shipping Velvet artifacts (prod plugins, release velvet-brain, multi-ABI TV APK).
# Pass --with-sim to also compile the host Linux headless EGL simulator (`velvet-sim`).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.local/bin:$HOME/.moon/bin:$PATH"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
if command -v mise >/dev/null 2>&1; then
  JAVA_HOME="${JAVA_HOME:-$(mise where java@temurin-17.0.21+9 2>/dev/null || true)}"
  export JAVA_HOME
  [ -n "${JAVA_HOME:-}" ] && export PATH="$JAVA_HOME/bin:$PATH"
fi

WITH_SIM=0
for arg in "$@"; do
  case "$arg" in
    --with-sim) WITH_SIM=1 ;;
    *) echo "Unknown flag: $arg" >&2; exit 2 ;;
  esac
done

echo "==> [1/4] Building shipping MoonBit WIT provider components..."
if [ -x "$ROOT/plugins/build.sh" ]; then
  (cd "$ROOT" && ./plugins/build.sh --prod-only)
fi

echo "==> [2/4] Building release velvet-brain (Goose ranker + Turso DB + Wasmtime)..."
(cd "$ROOT" && cargo build --release -p velvet-brain)

echo "==> [3/4] Cross-compiling Zig + Clay + GLES 3.2 TV engine (armv7 + arm64)..."
(
  cd "$ROOT/client-tv/engine"
  if [ "$WITH_SIM" -eq 1 ]; then
    zig build android-armv7 android-arm64 install
  else
    zig build android-armv7 android-arm64
  fi
)

mkdir -p "$ROOT/client-tv/android/app/src/main/jniLibs/armeabi-v7a"
mkdir -p "$ROOT/client-tv/android/app/src/main/jniLibs/arm64-v8a"
cp "$ROOT/client-tv/engine/zig-out/android-armv7/libvelvet_engine.so" \
   "$ROOT/client-tv/android/app/src/main/jniLibs/armeabi-v7a/libvelvet_engine.so"
cp "$ROOT/client-tv/engine/zig-out/android-arm64/libvelvet_engine.so" \
   "$ROOT/client-tv/android/app/src/main/jniLibs/arm64-v8a/libvelvet_engine.so"

echo "==> [4/4] Building multi-ABI zero-GMS Android TV / Fire TV release APK (R8 + resource shrink)..."
(cd "$ROOT/client-tv/android" && ./gradlew assembleRelease)

echo "==> Build complete:"
ls -lh "$ROOT/target/release/velvet-brain" \
       "$ROOT/client-tv/android/app/build/outputs/apk/release/app-release.apk"
